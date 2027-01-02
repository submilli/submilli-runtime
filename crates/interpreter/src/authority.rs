//! Deterministic package authority call graphs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::alias_bodies::AliasBodies;
use crate::compiler_error::{CompilerFailure, CompilerStage};
use crate::type_size::TypeLimits;
use crate::typechecker::rules::body_walk::{self, Visitor};
use crate::{
    ClosureBody, DocCapability, ExportKind, ExprId, MangledName, PackageDeclaration, Param,
    PostfixTarget, Sources, Span, StmtId, Type, TypeKind, TypedAst, TypedChainPart,
    TypedClassAccessor, TypedExprKind, TypedStmt, TypedStmtKind, TypedTypeDecl, Visibility,
};

const MAX_CALLABLES: usize = 1 << 16;
const MAX_EDGES: usize = 1 << 18;
const MAX_ROUTE_EFFECTS: usize = 1 << 18;
const MAX_WITNESS_WORK: usize = 1 << 24;

#[derive(Clone, Copy)]
struct AnalysisLimits {
    callables: usize,
    edges: usize,
    route_effects: usize,
    witness_work: usize,
}

impl Default for AnalysisLimits {
    fn default() -> Self {
        Self {
            callables: MAX_CALLABLES,
            edges: MAX_EDGES,
            route_effects: MAX_ROUTE_EFFECTS,
            witness_work: MAX_WITNESS_WORK,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityMap {
    pub callables: Vec<AuthorityCallable>,
    pub edges: Vec<AuthorityEdge>,
    pub routes: Vec<AuthorityRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityCallable {
    pub id: String,
    pub kind: AuthorityCallableKind,
    pub name: String,
    pub span: AuthoritySpan,
    pub exposure: AuthorityExposure,
    #[serde(default)]
    pub checks: Vec<AuthorityCheck>,
    pub direct_effects: Vec<AuthorityEffect>,
    pub transitive_effects: Vec<AuthorityEffect>,
}

/// A syntactic check invocation, not evidence of successful authorization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityCheck {
    pub span: AuthoritySpan,
    pub capability: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityCallableKind {
    Function,
    StaticMethod,
    Method,
    Constructor,
    Getter,
    Setter,
    Closure,
    FunctionValue,
    ModuleInitializer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityExposure {
    /// Reachable from outside the package, including through a subclass of
    /// an exported class.
    Public,
    Private,
    Initialization,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AuthoritySpan {
    pub path: String,
    pub start: AuthorityPosition,
    pub end: AuthorityPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AuthorityPosition {
    pub byte: u32,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AuthorityEffect {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
    pub sink: AuthoritySpan,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub known_bindings: BTreeMap<String, String>,
    pub unresolved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityEdge {
    pub caller: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub span: AuthoritySpan,
    pub unresolved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityRoute {
    pub callable: String,
    pub effects: Vec<AuthorityRouteEffect>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityRouteEffect {
    pub effect: AuthorityEffect,
    pub witness: Vec<AuthorityWitnessStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityWitnessStep {
    pub caller: String,
    pub target: String,
    pub span: AuthoritySpan,
}

struct Root {
    statements: Vec<StmtId>,
    expressions: Vec<ExprId>,
}

struct Node {
    callable: AuthorityCallable,
    root: Root,
    raw_span: Span,
}

#[derive(Clone)]
struct RawEdge {
    caller: usize,
    target: Option<usize>,
    span: AuthoritySpan,
    unresolved: bool,
    reason: Option<String>,
}

struct Propagation {
    adjacency: Vec<Vec<(usize, usize)>>,
    component_of: Vec<usize>,
    component_effects: Vec<BTreeSet<AuthorityEffect>>,
}

#[derive(Clone, Copy)]
struct CapabilityCallee<'a> {
    params: &'a [Param],
    capabilities: &'a [DocCapability],
}

/// Build the authority graph for one already-typechecked package.
pub fn analyse<'a>(
    declaration: &'a PackageDeclaration,
    ta: &'a TypedAst,
    sources: &'a Sources,
    dependencies: impl Iterator<Item = &'a PackageDeclaration>,
) -> Result<AuthorityMap, CompilerFailure> {
    let mut builder = Builder::new(
        declaration,
        ta,
        sources,
        dependencies,
        AnalysisLimits::default(),
    )?;
    builder.scan()?;
    builder.finish()
}

struct Builder<'a> {
    declaration: &'a PackageDeclaration,
    alias_bodies: AliasBodies,
    type_limits: TypeLimits,
    ta: &'a TypedAst,
    sources: &'a Sources,
    local_class_declarations: BTreeMap<MangledName, &'a crate::TypedClassDecl>,
    nodes: Vec<Node>,
    named: BTreeMap<MangledName, usize>,
    methods: BTreeMap<(MangledName, String), usize>,
    accessors: BTreeMap<(MangledName, String, bool), usize>,
    classes: BTreeMap<MangledName, Option<MangledName>>,
    closure_nodes: BTreeMap<ExprId, usize>,
    closure_globals: BTreeMap<MangledName, usize>,
    known_functions: BTreeSet<MangledName>,
    known_methods: BTreeSet<(MangledName, String)>,
    dynamically_dispatched_methods: BTreeSet<(MangledName, String)>,
    capability_functions: BTreeMap<MangledName, CapabilityCallee<'a>>,
    capability_methods: BTreeMap<(MangledName, String), CapabilityCallee<'a>>,
    class_hierarchy: BTreeMap<MangledName, Option<MangledName>>,
    external_classes: BTreeMap<MangledName, &'a crate::TypeSymbol>,
    external_surfaces: BTreeMap<MangledName, Rc<ExternalClassSurface>>,
    callable_interfaces: BTreeSet<MangledName>,
    static_value_bindings: BTreeSet<MangledName>,
    edges: Vec<RawEdge>,
    exposure_edges: Vec<(usize, usize)>,
    direct_effect_count: usize,
    check_count: usize,
    limits: AnalysisLimits,
}

impl<'a> Builder<'a> {
    fn new(
        declaration: &'a PackageDeclaration,
        ta: &'a TypedAst,
        sources: &'a Sources,
        dependencies: impl Iterator<Item = &'a PackageDeclaration>,
        limits: AnalysisLimits,
    ) -> Result<Self, CompilerFailure> {
        let local_class_declarations = ta
            .types
            .iter()
            .filter_map(|declaration| match declaration {
                TypedTypeDecl::Class(class) => Some((class.mangled_name.clone(), class)),
                _ => None,
            })
            .collect();
        let dependencies: Vec<_> = dependencies.collect();
        let mut builder = Self {
            declaration,
            alias_bodies: AliasBodies::of(ta, &dependencies),
            type_limits: TypeLimits::default(),
            ta,
            sources,
            local_class_declarations,
            nodes: Vec::new(),
            named: BTreeMap::new(),
            methods: BTreeMap::new(),
            accessors: BTreeMap::new(),
            classes: BTreeMap::new(),
            closure_nodes: BTreeMap::new(),
            closure_globals: BTreeMap::new(),
            known_functions: BTreeSet::new(),
            known_methods: BTreeSet::new(),
            dynamically_dispatched_methods: BTreeSet::new(),
            capability_functions: BTreeMap::new(),
            capability_methods: BTreeMap::new(),
            class_hierarchy: BTreeMap::new(),
            external_classes: BTreeMap::new(),
            external_surfaces: BTreeMap::new(),
            callable_interfaces: BTreeSet::new(),
            static_value_bindings: BTreeSet::new(),
            edges: Vec::new(),
            exposure_edges: Vec::new(),
            direct_effect_count: 0,
            check_count: 0,
            limits,
        };
        builder.index_callable_interfaces(declaration);
        for dependency in &dependencies {
            builder.index_callable_interfaces(dependency);
            builder.index_static_value_bindings(dependency);
        }
        builder.index_local()?;
        for dependency in dependencies {
            builder.index_dependency_declaration(dependency);
        }
        builder.expose_inherited_members(&exports(ta, ExportKind::Type))?;
        builder.link_implicit_constructors()?;
        Ok(builder)
    }

    fn index_local(&mut self) -> Result<(), CompilerFailure> {
        let exported_functions = value_exports(self.ta, self.declaration, ExportKind::Function);
        let exported_globals = value_exports(self.ta, self.declaration, ExportKind::Global);
        let exported_classes = exports(self.ta, ExportKind::Type);
        let public_statics = public_static_functions(self.declaration, &exported_classes);
        let local_class_names: BTreeSet<&'a str> = self
            .local_class_declarations
            .values()
            .map(|class| class.mangled_name.as_str())
            .collect();

        self.index_functions(&exported_functions, &public_statics, &local_class_names)?;
        self.index_classes(&exported_classes)?;
        self.index_closures()?;
        self.index_module_initializers(&exported_globals, &local_class_names)?;
        Ok(())
    }

    fn index_functions(
        &mut self,
        exported_functions: &BTreeSet<MangledName>,
        public_statics: &BTreeSet<MangledName>,
        local_class_names: &BTreeSet<&'a str>,
    ) -> Result<(), CompilerFailure> {
        let declared_static_accessors: BTreeMap<&MangledName, (AuthorityCallableKind, &str)> = self
            .declaration
            .runtime_types
            .values()
            .chain(self.declaration.types.values())
            .flat_map(|symbol| {
                let accessors = match &symbol.kind {
                    TypeKind::Class {
                        static_accessors, ..
                    } => static_accessors.as_slice(),
                    _ => &[],
                };
                accessors.iter().map(move |sa| {
                    let kind = match sa.accessor {
                        crate::AccessorSig::Getter { .. } => AuthorityCallableKind::Getter,
                        crate::AccessorSig::Setter { .. } => AuthorityCallableKind::Setter,
                    };
                    (&sa.function, (kind, symbol.mangled_name.as_str()))
                })
            })
            .collect();
        let local_static_methods: BTreeMap<MangledName, &str> = self
            .local_class_declarations
            .values()
            .flat_map(|class| {
                class.static_methods.keys().map(|name| {
                    (
                        crate::mangle::static_member(&class.mangled_name, name),
                        class.mangled_name.as_str(),
                    )
                })
            })
            .collect();
        for function in &self.ta.functions {
            let (kind, static_owner_class) = if let Some(&(kind, owner)) =
                declared_static_accessors.get(&function.mangled_name)
            {
                (kind, Some(owner))
            } else if let Some(&owner) = local_static_methods.get(&function.mangled_name) {
                (AuthorityCallableKind::StaticMethod, Some(owner))
            } else if let Some((owner, rest)) =
                local_static_owner(local_class_names, &function.mangled_name)
            {
                let kind = match parse_static_accessor_suffix(rest) {
                    Some((_, false)) => AuthorityCallableKind::Getter,
                    Some((_, true)) => AuthorityCallableKind::Setter,
                    None => AuthorityCallableKind::StaticMethod,
                };
                (kind, Some(owner))
            } else {
                (AuthorityCallableKind::Function, None)
            };
            let is_exported_fn = exported_functions.contains(&function.mangled_name)
                && static_owner_class
                    .is_none_or(|owner| class_exported_as_value(self.declaration, owner));
            let exposure = if is_exported_fn || public_statics.contains(&function.mangled_name) {
                AuthorityExposure::Public
            } else {
                AuthorityExposure::Private
            };
            let index = self.push_node(
                function.mangled_name.to_string(),
                kind,
                function.name.name.clone(),
                function.span,
                exposure,
                vec![function.body],
                Vec::new(),
            )?;
            self.named.insert(function.mangled_name.clone(), index);
        }
        Ok(())
    }

    fn index_classes(
        &mut self,
        exported_classes: &BTreeSet<MangledName>,
    ) -> Result<(), CompilerFailure> {
        for declaration in &self.ta.types {
            let TypedTypeDecl::Class(class) = declaration else {
                continue;
            };
            self.classes
                .insert(class.mangled_name.clone(), class.parent().cloned());
            self.class_hierarchy
                .insert(class.mangled_name.clone(), class.parent().cloned());
            let class_public = exported_classes.contains(&class.mangled_name);
            let ctor_public = class_public && self.constructor_is_public(&class.mangled_name);
            let ctor_mangled = crate::mangle::extend(&class.mangled_name, "constructor");
            let mut ctor_statements = Vec::new();
            if let Some(constructor) = &class.constructor {
                ctor_statements.push(constructor.body);
            }
            let ctor_expressions = class
                .fields
                .iter()
                .filter_map(|field| field.initializer)
                .collect();
            let ctor_span = class
                .constructor
                .as_ref()
                .map_or(class.name.span, |constructor| constructor.span);
            let ctor = self.push_node(
                ctor_mangled.to_string(),
                AuthorityCallableKind::Constructor,
                format!("new {}", class.name.name),
                ctor_span,
                if ctor_public {
                    AuthorityExposure::Public
                } else {
                    AuthorityExposure::Private
                },
                ctor_statements,
                ctor_expressions,
            )?;
            self.named.insert(ctor_mangled, ctor);

            for method in &class.methods {
                self.dynamically_dispatched_methods
                    .insert((class.mangled_name.clone(), method.name.name.clone()));
                let id = crate::mangle::extend(&class.mangled_name, &method.name.name);
                let index = self.push_node(
                    id.to_string(),
                    AuthorityCallableKind::Method,
                    format!("{}.{}", class.name.name, method.name.name),
                    method.name.span,
                    if class_public && method.visibility != Visibility::Private {
                        AuthorityExposure::Public
                    } else {
                        AuthorityExposure::Private
                    },
                    vec![method.body],
                    Vec::new(),
                )?;
                self.methods.insert(
                    (class.mangled_name.clone(), method.name.name.clone()),
                    index,
                );
            }
            for accessor in &class.accessors {
                let is_setter = matches!(accessor, TypedClassAccessor::Setter { .. });
                let suffix = if is_setter { "set" } else { "get" };
                let id = crate::mangle::extend(
                    &crate::mangle::extend(&class.mangled_name, suffix),
                    &accessor.name().name,
                )
                .to_string();
                let index = self.push_node(
                    id,
                    if is_setter {
                        AuthorityCallableKind::Setter
                    } else {
                        AuthorityCallableKind::Getter
                    },
                    format!("{}.{}", class.name.name, accessor.name().name),
                    accessor.name().span,
                    if class_public && accessor.visibility() != Visibility::Private {
                        AuthorityExposure::Public
                    } else {
                        AuthorityExposure::Private
                    },
                    vec![accessor.body()],
                    Vec::new(),
                )?;
                self.accessors.insert(
                    (
                        class.mangled_name.clone(),
                        accessor.name().name.clone(),
                        is_setter,
                    ),
                    index,
                );
            }
        }
        Ok(())
    }

    fn index_closures(&mut self) -> Result<(), CompilerFailure> {
        let expr_ids: Vec<_> = self
            .ta
            .expr_ids()
            .map_err(crate::typechecker::arena_failure)?
            .collect();
        for id in expr_ids {
            let expression = self
                .ta
                .try_expr(id)
                .map_err(crate::typechecker::arena_failure)?;
            let TypedExprKind::Closure { body, .. } = &expression.kind else {
                continue;
            };
            let name = self
                .ta
                .nested_function_names
                .get(&id)
                .or_else(|| self.ta.closure_names.get(&id))
                .map_or_else(|| "anonymous closure".to_string(), |name| name.name.clone());
            let path = self
                .sources
                .get(expression.span.file)
                .map_or("<unknown>", |source| source.path.as_str());
            let node_id = format!(
                "closure:{path}:{}:{}",
                expression.span.start, expression.span.end
            );
            let (statements, expressions) = match body {
                ClosureBody::Block(body) => (vec![*body], Vec::new()),
                ClosureBody::Expr(result) => (Vec::new(), vec![*result]),
            };
            let index = self.push_node(
                node_id,
                AuthorityCallableKind::Closure,
                name,
                expression.span,
                AuthorityExposure::Private,
                statements,
                expressions,
            )?;
            self.closure_nodes.insert(id, index);
        }
        Ok(())
    }

    fn index_module_initializers(
        &mut self,
        exported_globals: &BTreeSet<MangledName>,
        local_class_names: &BTreeSet<&'a str>,
    ) -> Result<(), CompilerFailure> {
        let local_static_fields: BTreeMap<MangledName, &str> = self
            .local_class_declarations
            .values()
            .flat_map(|class| {
                class.static_fields.keys().map(|name| {
                    (
                        crate::mangle::static_member(&class.mangled_name, name),
                        class.mangled_name.as_str(),
                    )
                })
            })
            .collect();
        // Pre-create nodes for inherited mutable function-valued static slots
        // before scanning top-level statements so top-level aliases
        // (`const f = Sub.run`) and top-level reassignments (`Sub.run = ...`)
        // attach to the same node without duplicating it.
        let globals_by_mangled: BTreeMap<&MangledName, &crate::TypedGlobal> = self
            .ta
            .globals
            .iter()
            .map(|g| (&g.mangled_name, g))
            .collect();
        let inherited_statics = crate::codegen::local_inherited_mutable_statics(self.ta);
        let exported_inherited_statics: BTreeSet<&MangledName> = inherited_statics
            .iter()
            .filter(|item| {
                item.public && class_exported_as_value(self.declaration, item.class.as_str())
            })
            .map(|item| &item.sub_global)
            .collect();
        for item in &inherited_statics {
            let Some(global) = globals_by_mangled.get(&item.sub_global).copied() else {
                continue;
            };
            if !may_be_callable(&global.ty, &self.callable_interfaces) {
                continue;
            }
            let exported = exported_inherited_statics.contains(&item.sub_global);
            self.ensure_rebindable_function_global(
                &item.sub_global,
                &global.name.name,
                global.span,
                exported,
            )?;
        }
        let mut linked_inherited: BTreeSet<MangledName> = BTreeSet::new();
        let mut module_roots: BTreeMap<u32, Vec<_>> = BTreeMap::new();
        for statement in &self.ta.top_level_statements {
            let span = self
                .ta
                .try_stmt(*statement)
                .map_err(crate::typechecker::arena_failure)?
                .span;
            module_roots
                .entry(span.file.0)
                .or_default()
                .push(*statement);
            if let TypedStmtKind::AssignGlobal {
                ident,
                mangled,
                target_ty,
                value,
            } = &self
                .ta
                .try_stmt(*statement)
                .map_err(crate::typechecker::arena_failure)?
                .kind
            {
                let owner = local_static_fields.get(mangled).copied().or_else(|| {
                    local_static_owner(local_class_names, mangled).map(|(owner, _)| owner)
                });
                let is_exported_global = exported_inherited_statics.contains(mangled)
                    || (exported_globals.contains(mangled)
                        && owner
                            .is_none_or(|owner| class_exported_as_value(self.declaration, owner)));
                self.index_function_global(ident, mangled, target_ty, *value, is_exported_global)?;
                if self.closure_globals.contains_key(mangled) {
                    self.link_inherited_static_functions(
                        &inherited_statics,
                        &globals_by_mangled,
                        &exported_inherited_statics,
                        &mut linked_inherited,
                    )?;
                }
            }
        }
        self.link_inherited_static_functions(
            &inherited_statics,
            &globals_by_mangled,
            &exported_inherited_statics,
            &mut linked_inherited,
        )?;
        for (file, statements) in module_roots {
            let file = crate::FileId(file);
            let span = self
                .ta
                .try_stmt(statements[0])
                .map_err(crate::typechecker::arena_failure)?
                .span;
            let path = self
                .sources
                .get(file)
                .map_or("<unknown>", |source| source.path.as_str());
            self.push_node(
                format!("module:{path}"),
                AuthorityCallableKind::ModuleInitializer,
                format!("module {path}"),
                span,
                AuthorityExposure::Initialization,
                statements,
                Vec::new(),
            )?;
        }
        Ok(())
    }

    fn index_function_global(
        &mut self,
        ident: &crate::Ident,
        mangled: &MangledName,
        target_ty: &Type,
        value: ExprId,
        exported: bool,
    ) -> Result<(), CompilerFailure> {
        let held = self.held_callable(value)?;
        if held.is_none() && !may_be_callable(target_ty, &self.callable_interfaces) {
            return Ok(());
        }
        let exposure = if exported {
            AuthorityExposure::Public
        } else {
            AuthorityExposure::Private
        };
        let target = if self.ta.rebindable_globals.contains_key(mangled) {
            let target =
                self.ensure_rebindable_function_global(mangled, &ident.name, ident.span, exported)?;
            if let Some(held) = held {
                self.add_edge(target, held, ident.span)?;
                self.add_exposure_edge(target, held, ident.span)?;
            }
            target
        } else if let Some(held) = held {
            held
        } else {
            let target = self.push_node(
                format!("global-function:{mangled}"),
                AuthorityCallableKind::FunctionValue,
                ident.name.clone(),
                ident.span,
                exposure,
                Vec::new(),
                Vec::new(),
            )?;
            self.add_unresolved(
                target,
                ident.span,
                "function-valued global target is not directly recoverable",
            )?;
            target
        };
        self.closure_globals.insert(mangled.clone(), target);
        if exported {
            self.nodes[target].callable.exposure = AuthorityExposure::Public;
        }
        Ok(())
    }

    fn ensure_rebindable_function_global(
        &mut self,
        mangled: &MangledName,
        name: &str,
        span: Span,
        exported: bool,
    ) -> Result<usize, CompilerFailure> {
        if let Some(existing) = self.closure_globals.get(mangled).copied() {
            if exported {
                self.nodes[existing].callable.exposure = AuthorityExposure::Public;
            }
            return Ok(existing);
        }
        let exposure = if exported {
            AuthorityExposure::Public
        } else {
            AuthorityExposure::Private
        };
        let node = self.push_node(
            format!("global-function:{mangled}"),
            AuthorityCallableKind::FunctionValue,
            name.to_string(),
            span,
            exposure,
            Vec::new(),
            Vec::new(),
        )?;
        self.add_unresolved(node, span, "function-valued global may be rebound")?;
        self.closure_globals.insert(mangled.clone(), node);
        Ok(node)
    }

    /// Link inherited mutable static slots (ordered parents-before-children) to
    /// their parent's function-value node once the parent enters
    /// `self.closure_globals`, so subsequent top-level aliases and calls through
    /// `Sub.fn` inherit transitive effects and exposure.
    fn link_inherited_static_functions(
        &mut self,
        inherited_statics: &[crate::codegen::LocalInheritedStatic],
        globals_by_mangled: &BTreeMap<&MangledName, &crate::TypedGlobal>,
        exported_inherited_statics: &BTreeSet<&MangledName>,
        linked: &mut BTreeSet<MangledName>,
    ) -> Result<(), CompilerFailure> {
        for item in inherited_statics {
            if linked.contains(&item.sub_global) {
                continue;
            }
            let Some(global) = globals_by_mangled.get(&item.sub_global).copied() else {
                continue;
            };
            let Some(parent_node) = self.closure_globals.get(&item.parent_global).copied() else {
                continue;
            };
            let exported = exported_inherited_statics.contains(&item.sub_global);
            let target = self.ensure_rebindable_function_global(
                &item.sub_global,
                &global.name.name,
                global.span,
                exported,
            )?;
            self.add_edge(target, parent_node, global.span)?;
            self.add_exposure_edge(target, parent_node, global.span)?;
            linked.insert(item.sub_global.clone());
        }
        Ok(())
    }

    fn expose_inherited_members(
        &mut self,
        exported_classes: &BTreeSet<MangledName>,
    ) -> Result<(), CompilerFailure> {
        let mut inheritance_work = 0usize;
        for exported in exported_classes {
            let Some(class) = self.local_class_declarations.get(exported).copied() else {
                continue;
            };
            let expose_statics = class_exported_as_value(self.declaration, exported.as_str());
            self.expose_local_instance_function_fields(exported, class, None)?;
            let (own_statics, own_static_accessors) = if expose_statics {
                self.expose_static_function_fields(exported, class.name.span)?;
                own_static_members(self.ta, self.declaration, class)
            } else {
                (BTreeSet::new(), BTreeSet::new())
            };
            let mut seen = InheritedNames {
                methods: class
                    .methods
                    .iter()
                    .map(|method| method.name.name.clone())
                    .collect(),
                accessors: class
                    .accessors
                    .iter()
                    .map(|accessor| {
                        (
                            accessor.name().name.clone(),
                            matches!(accessor, TypedClassAccessor::Setter { .. }),
                        )
                    })
                    .collect(),
                statics: own_statics,
                static_accessors: own_static_accessors,
                fields: class
                    .fields
                    .iter()
                    .map(|field| field.name.name.clone())
                    .collect(),
            };
            let mut parent = class.parent().cloned();
            for _ in 0..=self.class_hierarchy.len() {
                let Some(parent_name) = parent else {
                    break;
                };
                if let Some(parent_class) = self.local_class_declarations.get(&parent_name).copied()
                {
                    let (parent_static_accessors, static_count) = if expose_statics {
                        let accessors =
                            local_parent_static_accessors(self.ta, self.declaration, parent_class);
                        let count = parent_class
                            .static_methods
                            .len()
                            .saturating_add(parent_class.static_fields.len())
                            .saturating_add(accessors.len());
                        (accessors, count)
                    } else {
                        (Vec::new(), 0)
                    };
                    inheritance_work = checked_authority_budget(
                        inheritance_work,
                        parent_class
                            .methods
                            .len()
                            .saturating_add(parent_class.accessors.len())
                            .saturating_add(parent_class.fields.len())
                            .saturating_add(static_count),
                        self.limits.route_effects,
                        class.name.span,
                        "inherited-member work",
                    )?;
                    self.expose_local_inherited_methods(
                        parent_class,
                        &parent_name,
                        &mut seen.methods,
                    );
                    self.expose_local_inherited_accessors(
                        parent_class,
                        &parent_name,
                        &mut seen.accessors,
                    );
                    self.expose_local_instance_function_fields(
                        exported,
                        parent_class,
                        Some(&mut seen.fields),
                    )?;
                    if expose_statics {
                        self.expose_local_inherited_statics(
                            exported,
                            parent_class,
                            &parent_name,
                            &parent_static_accessors,
                            class.name.span,
                            &mut seen,
                        )?;
                    }
                    parent = parent_class.parent().cloned();
                    continue;
                }
                let Some(surface) = self.external_surfaces.get(&parent_name).cloned() else {
                    break;
                };
                inheritance_work = checked_authority_budget(
                    inheritance_work,
                    surface.member_count(),
                    self.limits.route_effects,
                    class.name.span,
                    "inherited-member work",
                )?;
                self.expose_external_inherited_members(
                    exported,
                    &parent_name,
                    class.name.span,
                    surface.as_ref(),
                    expose_statics,
                    &mut seen,
                )?;
                parent = surface.parent.clone();
            }
        }
        Ok(())
    }

    fn expose_local_instance_function_fields(
        &mut self,
        exported: &MangledName,
        class: &crate::TypedClassDecl,
        mut seen: Option<&mut BTreeSet<String>>,
    ) -> Result<(), CompilerFailure> {
        let fields = class
            .fields
            .iter()
            .filter_map(|field| {
                let newly_visible = seen
                    .as_deref_mut()
                    .is_none_or(|seen| seen.insert(field.name.name.clone()));
                (newly_visible
                    && field.visibility != Visibility::Private
                    && may_be_callable(&field.ty, &self.callable_interfaces))
                .then_some((
                    field.name.name.clone(),
                    field.name.span,
                    field.initializer,
                    field.readonly,
                ))
            })
            .collect::<Vec<_>>();
        for (name, span, initializer, readonly) in fields {
            let initial_target = match initializer {
                Some(initializer) => self.held_callable(initializer)?,
                None => None,
            };
            let target = self.push_node(
                format!("instance-field:{exported}:{}:{name}", class.mangled_name),
                AuthorityCallableKind::FunctionValue,
                format!("{exported}.{name}"),
                span,
                AuthorityExposure::Public,
                Vec::new(),
                Vec::new(),
            )?;
            let reason = if let Some(initial_target) = initial_target {
                self.add_edge(target, initial_target, span)?;
                self.add_exposure_edge(target, initial_target, span)?;
                if readonly {
                    "readonly function field may be reassigned during construction"
                } else {
                    "public function field may be reassigned"
                }
            } else {
                "function-valued instance field target is not directly recoverable"
            };
            self.add_unresolved(target, span, reason)?;
        }
        Ok(())
    }

    fn expose_local_inherited_methods(
        &mut self,
        class: &crate::TypedClassDecl,
        owner: &MangledName,
        seen: &mut BTreeSet<String>,
    ) {
        for method in &class.methods {
            if method.visibility != Visibility::Private
                && seen.insert(method.name.name.clone())
                && let Some(target) = self.methods.get(&(owner.clone(), method.name.name.clone()))
            {
                self.nodes[*target].callable.exposure = AuthorityExposure::Public;
            }
        }
    }

    fn expose_local_inherited_accessors(
        &mut self,
        class: &crate::TypedClassDecl,
        owner: &MangledName,
        seen: &mut BTreeSet<(String, bool)>,
    ) {
        for accessor in &class.accessors {
            let setter = matches!(accessor, TypedClassAccessor::Setter { .. });
            let key = (accessor.name().name.clone(), setter);
            if accessor.visibility() != Visibility::Private
                && seen.insert(key.clone())
                && let Some(target) = self.accessors.get(&(owner.clone(), key.0, setter))
            {
                self.nodes[*target].callable.exposure = AuthorityExposure::Public;
            }
        }
    }

    fn expose_local_inherited_statics(
        &mut self,
        exported: &MangledName,
        class: &crate::TypedClassDecl,
        owner: &MangledName,
        static_accessors: &[LocalStaticAccessor],
        span: Span,
        seen: &mut InheritedNames,
    ) -> Result<(), CompilerFailure> {
        for (name, visibility) in &class.static_methods {
            if *visibility != Visibility::Private
                && !seen.has_static_accessor(name)
                && seen.statics.insert(name.clone())
                && let Some(target) = self.named.get(&crate::mangle::static_member(owner, name))
            {
                self.nodes[*target].callable.exposure = AuthorityExposure::Public;
            }
        }
        for accessor in static_accessors {
            if accessor.is_public
                && !seen.statics.contains(&accessor.name)
                && seen
                    .static_accessors
                    .insert((accessor.name.clone(), accessor.is_setter))
                && let Some(target) = self.named.get(&accessor.function)
            {
                self.nodes[*target].callable.exposure = AuthorityExposure::Public;
            }
        }
        let function_fields = class
            .static_fields
            .iter()
            .filter(|(name, field)| {
                !seen.statics.contains(*name)
                    && !seen.has_static_accessor(name)
                    && field.visibility != Visibility::Private
                    && may_be_callable(&field.ty, &self.callable_interfaces)
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for name in function_fields {
            seen.statics.insert(name.clone());
            if let Some(target) = self.static_function_target(owner, &name) {
                self.nodes[target].callable.exposure = AuthorityExposure::Public;
            } else {
                let target = self.push_node(
                    format!("inherited-static-field:{exported}:{owner}:{name}"),
                    AuthorityCallableKind::FunctionValue,
                    format!("{exported}.{name}"),
                    span,
                    AuthorityExposure::Public,
                    Vec::new(),
                    Vec::new(),
                )?;
                self.add_unresolved(
                    target,
                    span,
                    "static function field target is not directly recoverable",
                )?;
            }
        }
        Ok(())
    }

    fn expose_static_function_fields(
        &mut self,
        owner: &MangledName,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let Some(class) = self.local_class_declarations.get(owner).copied() else {
            return Ok(());
        };
        let names = class
            .static_fields
            .iter()
            .filter(|(_, field)| {
                field.visibility != Visibility::Private
                    && may_be_callable(&field.ty, &self.callable_interfaces)
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        checked_authority_budget(
            self.nodes.len(),
            names.len(),
            self.limits.callables,
            span,
            "callable",
        )?;
        checked_authority_budget(
            self.direct_effect_count,
            names.len(),
            self.limits.route_effects,
            span,
            "direct effect",
        )?;
        for name in names {
            if let Some(target) = self.static_function_target(owner, &name) {
                self.nodes[target].callable.exposure = AuthorityExposure::Public;
            } else {
                let target = self.push_node(
                    format!("static-field:{owner}:{name}"),
                    AuthorityCallableKind::FunctionValue,
                    format!("{owner}.{name}"),
                    span,
                    AuthorityExposure::Public,
                    Vec::new(),
                    Vec::new(),
                )?;
                self.add_unresolved(
                    target,
                    span,
                    "static function field target is not directly recoverable",
                )?;
            }
        }
        Ok(())
    }

    fn static_function_target(&self, owner: &MangledName, name: &str) -> Option<usize> {
        let exact = crate::mangle::static_member(owner, name);
        self.closure_globals.get(&exact).copied()
    }

    fn expose_external_inherited_members(
        &mut self,
        exported: &MangledName,
        owner: &MangledName,
        span: Span,
        surface: &ExternalClassSurface,
        expose_statics: bool,
        seen: &mut InheritedNames,
    ) -> Result<(), CompilerFailure> {
        for name in &surface.methods {
            if seen.methods.insert(name.clone()) {
                self.push_external_inherited_surface(
                    exported,
                    owner,
                    name,
                    AuthorityCallableKind::Method,
                    span,
                )?;
            }
        }
        for (name, setter) in &surface.accessors {
            if seen.accessors.insert((name.clone(), *setter)) {
                self.push_external_inherited_surface(
                    exported,
                    owner,
                    name,
                    if *setter {
                        AuthorityCallableKind::Setter
                    } else {
                        AuthorityCallableKind::Getter
                    },
                    span,
                )?;
            }
        }
        for name in &surface.function_fields {
            if seen.fields.insert(name.clone()) {
                self.push_external_inherited_surface(
                    exported,
                    owner,
                    name,
                    AuthorityCallableKind::FunctionValue,
                    span,
                )?;
            }
        }
        if !expose_statics {
            return Ok(());
        }
        for name in &surface.statics {
            if !seen.has_static_accessor(name) && seen.statics.insert(name.clone()) {
                self.push_external_inherited_surface(
                    exported,
                    owner,
                    name,
                    AuthorityCallableKind::StaticMethod,
                    span,
                )?;
            }
        }
        for accessor in &surface.static_accessors {
            if !seen.statics.contains(&accessor.name)
                && seen
                    .static_accessors
                    .insert((accessor.name.clone(), accessor.is_setter))
            {
                let kind = if accessor.is_setter {
                    AuthorityCallableKind::Setter
                } else {
                    AuthorityCallableKind::Getter
                };
                let index = self.push_node(
                    format!(
                        "inherited-static:{exported}:{owner}:{kind:?}:{}",
                        accessor.name
                    ),
                    kind,
                    format!("{exported}.{}", accessor.name),
                    span,
                    AuthorityExposure::Public,
                    Vec::new(),
                    Vec::new(),
                )?;
                if let Some(callee) = self.capability_functions.get(&accessor.function).copied() {
                    self.record_external_inherited_callee_capabilities(index, callee, span)?;
                }
                self.add_unresolved(
                    index,
                    span,
                    "external inherited member body is not locally analyzable",
                )?;
            }
        }
        for name in &surface.static_function_fields {
            if !seen.has_static_accessor(name) && seen.statics.insert(name.clone()) {
                self.push_external_inherited_surface(
                    exported,
                    owner,
                    name,
                    AuthorityCallableKind::FunctionValue,
                    span,
                )?;
            }
        }
        Ok(())
    }

    fn push_external_inherited_surface(
        &mut self,
        exported: &MangledName,
        owner: &MangledName,
        name: &str,
        kind: AuthorityCallableKind,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let index = self.push_node(
            format!("inherited:{exported}:{owner}:{kind:?}:{name}"),
            kind,
            format!("{exported}.{name}"),
            span,
            AuthorityExposure::Public,
            Vec::new(),
            Vec::new(),
        )?;
        self.add_external_inherited_capabilities(index, owner, name, kind, span)?;
        self.add_unresolved(
            index,
            span,
            "external inherited member body is not locally analyzable",
        )
    }

    fn add_external_inherited_capabilities(
        &mut self,
        index: usize,
        owner: &MangledName,
        name: &str,
        kind: AuthorityCallableKind,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let callee = match kind {
            AuthorityCallableKind::Method => self
                .capability_methods
                .get(&(owner.clone(), name.to_string()))
                .copied(),
            AuthorityCallableKind::StaticMethod => self
                .capability_functions
                .get(&crate::mangle::static_member(owner, name))
                .copied(),
            _ => None,
        };
        if let Some(callee) = callee {
            self.record_external_inherited_callee_capabilities(index, callee, span)?;
        }
        Ok(())
    }

    fn record_external_inherited_callee_capabilities(
        &mut self,
        index: usize,
        callee: CapabilityCallee<'a>,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        checked_authority_budget(
            self.direct_effect_count,
            callee.capabilities.len().saturating_add(1),
            self.limits.route_effects,
            span,
            "direct effect",
        )?;
        let mut effects = Vec::with_capacity(callee.capabilities.len());
        for capability in callee.capabilities {
            let derived =
                crate::derive_call_site_capability(capability, callee.params, self.ta, &[])
                    .map_err(|error| {
                        error.fatal.unwrap_or_else(|| {
                            crate::typechecker::invariant_failure(
                                "inherited capability derivation failed without a typed failure",
                            )
                        })
                    })?;
            let unresolved = capability.bindings.iter().any(|binding| {
                matches!(
                    binding.kind,
                    crate::DocCapabilityBindingKind::Parameter { .. }
                )
            });
            effects.push(AuthorityEffect {
                capability: Some(derived.capability),
                sink: source_span(self.sources, span)?,
                known_bindings: derived.known_bindings,
                unresolved,
                reason: unresolved.then(|| {
                    "some inherited capability bindings depend on caller arguments".to_string()
                }),
            });
        }
        for effect in effects {
            self.push_effect(index, effect, span)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_node(
        &mut self,
        id: String,
        kind: AuthorityCallableKind,
        name: String,
        span: Span,
        exposure: AuthorityExposure,
        statements: Vec<StmtId>,
        expressions: Vec<ExprId>,
    ) -> Result<usize, CompilerFailure> {
        check_limit(self.nodes.len(), self.limits.callables, span, "callable")?;
        let index = self.nodes.len();
        self.nodes.push(Node {
            callable: AuthorityCallable {
                id,
                kind,
                name,
                span: source_span(self.sources, span)?,
                exposure,
                checks: Vec::new(),
                direct_effects: Vec::new(),
                transitive_effects: Vec::new(),
            },
            root: Root {
                statements,
                expressions,
            },
            raw_span: span,
        });
        Ok(index)
    }

    fn link_implicit_constructors(&mut self) -> Result<(), CompilerFailure> {
        for declaration in &self.ta.types {
            let TypedTypeDecl::Class(class) = declaration else {
                continue;
            };
            let (None, Some(parent)) = (&class.constructor, class.parent()) else {
                continue;
            };
            let child = crate::mangle::extend(&class.mangled_name, "constructor");
            let parent = crate::mangle::extend(parent, "constructor");
            let Some(&caller) = self.named.get(&child) else {
                continue;
            };
            if let Some(&target) = self.named.get(&parent) {
                self.add_edge(caller, target, class.name.span)?;
            } else {
                self.add_unresolved(caller, class.name.span, "inherited constructor target")?;
            }
        }
        Ok(())
    }

    fn scan(&mut self) -> Result<(), CompilerFailure> {
        for caller in 0..self.nodes.len() {
            let statements = self.nodes[caller].root.statements.clone();
            let expressions = self.nodes[caller].root.expressions.clone();
            if self.nodes[caller].callable.kind == AuthorityCallableKind::Closure {
                for &expression in &expressions {
                    if let Some(target) = self.held_callable(expression)? {
                        let span = self
                            .ta
                            .try_expr(expression)
                            .map_err(crate::typechecker::arena_failure)?
                            .span;
                        self.add_exposure_edge(caller, target, span)?;
                    }
                }
            }
            let ta = self.ta;
            let mut visitor = CallVisitor {
                builder: self,
                caller,
            };
            body_walk::walk_roots(ta, statements, expressions, &mut visitor)?;
        }
        self.propagate_callable_exposure();
        self.edges.sort_by_key(|edge| edge_key(edge, &self.nodes));
        self.edges
            .dedup_by(|a, b| edge_key(a, &self.nodes) == edge_key(b, &self.nodes));
        Ok(())
    }

    fn add_exposure_edge(
        &mut self,
        caller: usize,
        target: usize,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        check_limit(
            self.exposure_edges.len(),
            self.limits.edges,
            span,
            "callable-exposure edge",
        )?;
        self.exposure_edges.push((caller, target));
        Ok(())
    }

    fn propagate_callable_exposure(&mut self) {
        let mut outgoing = vec![Vec::new(); self.nodes.len()];
        for &(caller, target) in &self.exposure_edges {
            outgoing[caller].push(target);
        }
        let mut pending = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                (node.callable.exposure == AuthorityExposure::Public).then_some(index)
            })
            .collect::<VecDeque<_>>();
        while let Some(caller) = pending.pop_front() {
            for &target in &outgoing[caller] {
                if self.nodes[target].callable.exposure == AuthorityExposure::Private {
                    self.nodes[target].callable.exposure = AuthorityExposure::Public;
                    pending.push_back(target);
                }
            }
        }
    }

    fn add_edge(
        &mut self,
        caller: usize,
        target: usize,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        self.push_edge(
            RawEdge {
                caller,
                target: Some(target),
                span: source_span(self.sources, span)?,
                unresolved: false,
                reason: None,
            },
            span,
        )
    }

    /// What a member read's receiver is: `ty` without its `null` and
    /// `undefined`, with alias references read as their bodies.
    fn receiver_type(&self, ty: &Type) -> Result<Type, CompilerFailure> {
        let resolved = self
            .alias_bodies
            .resolve_members(ty, &self.type_limits)
            .map_err(|exceeded| exceeded.into_failure(CompilerStage::Infer, None))?;
        Ok(crate::typechecker::infer::narrowing::strip_nullish(
            resolved.as_ref().unwrap_or(ty),
        ))
    }

    fn add_unresolved(
        &mut self,
        caller: usize,
        span: Span,
        reason: &str,
    ) -> Result<(), CompilerFailure> {
        let effect = AuthorityEffect {
            capability: None,
            sink: source_span(self.sources, span)?,
            known_bindings: BTreeMap::new(),
            unresolved: true,
            reason: Some(reason.to_string()),
        };
        self.push_effect(caller, effect, span)?;
        self.push_edge(
            RawEdge {
                caller,
                target: None,
                span: source_span(self.sources, span)?,
                unresolved: true,
                reason: Some(reason.to_string()),
            },
            span,
        )
    }

    fn push_edge(&mut self, edge: RawEdge, span: Span) -> Result<(), CompilerFailure> {
        check_limit(self.edges.len(), self.limits.edges, span, "edge")?;
        self.edges.push(edge);
        Ok(())
    }

    fn push_effect(
        &mut self,
        caller: usize,
        effect: AuthorityEffect,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        check_limit(
            self.direct_effect_count,
            self.limits.route_effects,
            span,
            "direct effect",
        )?;
        self.direct_effect_count += 1;
        self.nodes[caller].callable.direct_effects.push(effect);
        Ok(())
    }

    fn add_capability_effects(
        &mut self,
        caller: usize,
        callee: CapabilityCallee<'_>,
        args: &[ExprId],
        span: Span,
    ) -> Result<(), CompilerFailure> {
        for capability in callee.capabilities {
            let derived =
                crate::derive_call_site_capability(capability, callee.params, self.ta, args)
                    .map_err(|error| {
                        error.fatal.unwrap_or_else(|| {
                            crate::typechecker::invariant_failure(
                                "capability derivation failed without a typed failure",
                            )
                        })
                    })?;
            self.push_effect(
                caller,
                AuthorityEffect {
                    capability: Some(derived.capability),
                    sink: source_span(self.sources, span)?,
                    known_bindings: derived.known_bindings,
                    unresolved: false,
                    reason: None,
                },
                span,
            )?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<AuthorityMap, CompilerFailure> {
        for node in &mut self.nodes {
            node.callable.direct_effects.sort();
            node.callable.direct_effects.dedup();
        }
        let propagation = self.propagate_effects()?;
        for (index, component) in propagation.component_of.iter().enumerate() {
            self.nodes[index].callable.transitive_effects = propagation.component_effects
                [*component]
                .iter()
                .cloned()
                .collect();
        }
        let mut routes = self.build_routes(&propagation.adjacency)?;
        let edges = self.export_edges();
        let mut callables: Vec<_> = self.nodes.into_iter().map(|node| node.callable).collect();
        callables.sort_by(|a, b| a.id.cmp(&b.id));
        routes.sort_by(|a, b| a.callable.cmp(&b.callable));
        Ok(AuthorityMap {
            callables,
            edges,
            routes,
        })
    }

    fn propagate_effects(&self) -> Result<Propagation, CompilerFailure> {
        let adjacency = adjacency(self.nodes.len(), &self.edges);
        let (component_of, components) = strongly_connected_components(&adjacency);
        let mut component_effects = components
            .iter()
            .map(|members| {
                members
                    .iter()
                    .flat_map(|member| self.nodes[*member].callable.direct_effects.iter().cloned())
                    .collect::<BTreeSet<_>>()
            })
            .collect::<Vec<_>>();
        let (component_edges, topo) = component_dag(&component_of, components.len(), &self.edges);
        let first_span = self
            .nodes
            .first()
            .map_or(Span::at(crate::FileId(0)), |node| node.raw_span);
        let mut propagated_entries = component_effects
            .iter()
            .try_fold(0usize, |total, effects| total.checked_add(effects.len()))
            .ok_or_else(|| {
                limit(
                    first_span,
                    "authority analysis direct-effect count overflows the platform limit"
                        .to_string(),
                )
            })?;
        let mut propagation_work = 0usize;
        for component in topo.into_iter().rev() {
            let span = self.nodes[components[component][0]].raw_span;
            let mut downstream = BTreeSet::new();
            for target in &component_edges[component] {
                propagation_work = checked_authority_budget(
                    propagation_work,
                    component_effects[*target].len(),
                    self.limits.route_effects,
                    span,
                    "propagation work",
                )?;
                for effect in &component_effects[*target] {
                    if !component_effects[component].contains(effect) {
                        downstream.insert(effect.clone());
                    }
                }
            }
            propagated_entries = checked_authority_budget(
                propagated_entries,
                downstream.len(),
                self.limits.route_effects,
                span,
                "propagated effect",
            )?;
            component_effects[component].extend(downstream);
        }
        let mut route_effects = 0usize;
        for component in &component_of {
            let span = self.nodes[components[*component][0]].raw_span;
            route_effects = checked_authority_budget(
                route_effects,
                component_effects[*component].len(),
                self.limits.route_effects,
                span,
                "route effect",
            )?;
        }
        Ok(Propagation {
            adjacency,
            component_of,
            component_effects,
        })
    }

    fn build_routes(
        &self,
        adjacency: &[Vec<(usize, usize)>],
    ) -> Result<Vec<AuthorityRoute>, CompilerFailure> {
        let mut routes = Vec::new();
        let mut witness_work = 0usize;
        for (route, node) in self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.callable.exposure != AuthorityExposure::Private)
        {
            let mut effects = Vec::new();
            for effect in &node.callable.transitive_effects {
                effects.push(AuthorityRouteEffect {
                    effect: effect.clone(),
                    witness: witness(
                        route,
                        effect,
                        adjacency,
                        &self.edges,
                        &self.nodes,
                        &mut witness_work,
                        self.limits.witness_work,
                    )?,
                });
            }
            routes.push(AuthorityRoute {
                callable: node.callable.id.clone(),
                effects,
            });
        }
        Ok(routes)
    }

    fn export_edges(&self) -> Vec<AuthorityEdge> {
        self.edges
            .iter()
            .map(|edge| AuthorityEdge {
                caller: self.nodes[edge.caller].callable.id.clone(),
                target: edge
                    .target
                    .map(|target| self.nodes[target].callable.id.clone()),
                span: edge.span.clone(),
                unresolved: edge.unresolved,
                reason: edge.reason.clone(),
            })
            .collect()
    }

    fn index_dependency_declaration(&mut self, declaration: &'a PackageDeclaration) {
        self.index_dependency_functions(declaration);
        self.index_dependency_classes(declaration);
        self.index_dependency_interfaces(declaration);
    }

    fn index_dependency_functions(&mut self, declaration: &'a PackageDeclaration) {
        for symbol in declaration.values.values() {
            if let crate::ValueKind::Function { params, doc, .. } = &symbol.kind {
                self.known_functions.insert(symbol.mangled_name.clone());
                if let Some(doc) = doc.as_ref().filter(|doc| !doc.capabilities.is_empty()) {
                    self.capability_functions.insert(
                        symbol.mangled_name.clone(),
                        CapabilityCallee {
                            params,
                            capabilities: &doc.capabilities,
                        },
                    );
                }
            }
        }
    }

    fn index_dependency_classes(&mut self, declaration: &'a PackageDeclaration) {
        for symbol in declaration
            .runtime_types
            .values()
            .chain(declaration.types.values())
        {
            if matches!(symbol.kind, TypeKind::Class { .. }) {
                self.external_classes
                    .insert(symbol.mangled_name.clone(), symbol);
                if let Some(surface) = external_class_surface(symbol, &self.callable_interfaces) {
                    self.external_surfaces
                        .insert(symbol.mangled_name.clone(), Rc::new(surface));
                }
            }
        }
        for class in package_classes(declaration) {
            self.class_hierarchy
                .insert(class.name.clone(), class.parent.clone());
            for (name, method) in class.methods {
                let key = (class.name.clone(), name.clone());
                self.known_methods.insert(key.clone());
                self.dynamically_dispatched_methods.insert(key);
                if let Some(doc) = method
                    .doc
                    .as_ref()
                    .filter(|doc| !doc.capabilities.is_empty())
                {
                    self.capability_methods.insert(
                        (class.name.clone(), name.clone()),
                        CapabilityCallee {
                            params: &method.params,
                            capabilities: &doc.capabilities,
                        },
                    );
                }
            }
            for (name, method) in class.statics {
                let mangled = crate::mangle::static_member(&class.name, name);
                self.known_functions.insert(mangled.clone());
                if let Some(doc) = method
                    .doc
                    .as_ref()
                    .filter(|doc| !doc.capabilities.is_empty())
                {
                    self.capability_functions.insert(
                        mangled,
                        CapabilityCallee {
                            params: &method.params,
                            capabilities: &doc.capabilities,
                        },
                    );
                }
            }
            for accessor in class.static_accessors {
                self.known_functions.insert(accessor.function.clone());
                if let Some(doc) = accessor
                    .doc
                    .as_ref()
                    .filter(|doc| !doc.capabilities.is_empty())
                {
                    let params: &[Param] = match &accessor.accessor {
                        crate::AccessorSig::Getter { .. } => &[],
                        crate::AccessorSig::Setter { param, .. } => std::slice::from_ref(param),
                    };
                    self.capability_functions.insert(
                        accessor.function.clone(),
                        CapabilityCallee {
                            params,
                            capabilities: &doc.capabilities,
                        },
                    );
                }
            }
        }
    }

    fn index_dependency_interfaces(&mut self, declaration: &'a PackageDeclaration) {
        for symbol in declaration
            .runtime_types
            .values()
            .chain(declaration.types.values())
        {
            let TypeKind::Interface {
                methods,
                call,
                construct,
                dispatch,
                ..
            } = &symbol.kind
            else {
                continue;
            };
            // A signature's host function is a function of its own symbol.
            for (signature, mangled) in [
                (call, crate::mangle::call_signature(&symbol.mangled_name)),
                (
                    construct,
                    crate::mangle::construct_signature(&symbol.mangled_name),
                ),
            ] {
                let Some(signature) = signature else {
                    continue;
                };
                self.known_functions.insert(mangled.clone());
                if let Some(doc) = signature
                    .doc
                    .as_ref()
                    .filter(|doc| !doc.capabilities.is_empty())
                {
                    self.capability_functions.insert(
                        mangled,
                        CapabilityCallee {
                            params: &signature.params,
                            capabilities: &doc.capabilities,
                        },
                    );
                }
            }
            for (name, method) in methods {
                let key = (symbol.mangled_name.clone(), name.clone());
                self.known_methods.insert(key.clone());
                if *dispatch == crate::Dispatch::VTable {
                    self.dynamically_dispatched_methods.insert(key.clone());
                }
                if let Some(doc) = method
                    .doc
                    .as_ref()
                    .filter(|doc| !doc.capabilities.is_empty())
                {
                    self.capability_methods.insert(
                        key,
                        CapabilityCallee {
                            params: &method.params,
                            capabilities: &doc.capabilities,
                        },
                    );
                }
            }
        }
    }

    fn index_callable_interfaces(&mut self, declaration: &PackageDeclaration) {
        fn walk_types(
            types: &BTreeMap<String, crate::TypeSymbol>,
            namespaces: &BTreeMap<String, crate::NamespaceSymbol>,
            out: &mut BTreeSet<MangledName>,
        ) {
            for symbol in types.values() {
                if let TypeKind::Interface { call: Some(_), .. } = &symbol.kind {
                    out.insert(symbol.mangled_name.clone());
                }
            }
            for namespace in namespaces.values() {
                walk_types(&namespace.types, &namespace.namespaces, out);
            }
        }
        walk_types(
            &declaration.types,
            &declaration.namespaces,
            &mut self.callable_interfaces,
        );
        for symbol in declaration.runtime_types.values() {
            if let TypeKind::Interface { call: Some(_), .. } = &symbol.kind {
                self.callable_interfaces.insert(symbol.mangled_name.clone());
            }
        }
    }

    fn index_static_value_bindings(&mut self, declaration: &PackageDeclaration) {
        declaration.collect_static_value_bindings(&mut self.static_value_bindings);
    }

    fn is_static_value_binding(&self, id: ExprId) -> Result<bool, CompilerFailure> {
        let expr = self
            .ta
            .try_expr(id)
            .map_err(crate::typechecker::arena_failure)?;
        Ok(matches!(
            &expr.kind,
            TypedExprKind::GlobalRef { mangled, .. }
                if self.static_value_bindings.contains(mangled)
        ))
    }

    fn local_method(&self, class: &MangledName, name: &str) -> Option<usize> {
        let mut class = class.clone();
        for _ in 0..=self.classes.len() {
            if let Some(&target) = self.methods.get(&(class.clone(), name.to_string())) {
                return Some(target);
            }
            class = self.classes.get(&class)?.clone()?;
        }
        None
    }

    fn capability_method(&self, class: &MangledName, name: &str) -> Option<CapabilityCallee<'a>> {
        let mut class = class.clone();
        for _ in 0..=self.class_hierarchy.len() {
            if self
                .known_methods
                .contains(&(class.clone(), name.to_string()))
            {
                return self
                    .capability_methods
                    .get(&(class.clone(), name.to_string()))
                    .copied();
            }
            class = self.class_hierarchy.get(&class)?.clone()?;
        }
        None
    }

    fn known_method(&self, class: &MangledName, name: &str) -> bool {
        let mut class = class.clone();
        for _ in 0..=self.class_hierarchy.len() {
            if self
                .known_methods
                .contains(&(class.clone(), name.to_string()))
            {
                return true;
            }
            let Some(parent) = self.class_hierarchy.get(&class) else {
                return false;
            };
            let Some(parent) = parent else {
                return false;
            };
            class = parent.clone();
        }
        false
    }

    fn method_is_dynamic(&self, class: &MangledName, name: &str) -> bool {
        let mut class = class.clone();
        for _ in 0..=self.class_hierarchy.len() {
            let key = (class.clone(), name.to_string());
            if self.known_methods.contains(&key) || self.methods.contains_key(&key) {
                return self.dynamically_dispatched_methods.contains(&key);
            }
            let Some(Some(parent)) = self.class_hierarchy.get(&class) else {
                return false;
            };
            class = parent.clone();
        }
        false
    }

    fn external_accessor_exists(&self, class: &MangledName, name: &str, setter: bool) -> bool {
        let Some(symbol) = self.external_classes.get(class) else {
            return false;
        };
        let TypeKind::Class {
            fields, accessors, ..
        } = &symbol.kind
        else {
            return false;
        };
        fields
            .get(name)
            .is_none_or(|field| field.visibility != Visibility::Private)
            && accessors.iter().any(|accessor| match accessor {
                crate::AccessorSig::Getter {
                    name: candidate, ..
                } => !setter && candidate == name,
                crate::AccessorSig::Setter {
                    name: candidate, ..
                } => setter && candidate == name,
            })
    }

    /// `id` with the wrappers that pass a value through unchanged peeled off:
    /// casts, assertions, narrowing and sequences.
    fn peel_value_wrappers(&self, mut id: ExprId) -> Result<ExprId, CompilerFailure> {
        for _ in 0..self.ta.exprs_len() {
            let expression = self
                .ta
                .try_expr(id)
                .map_err(crate::typechecker::arena_failure)?;
            match &expression.kind {
                TypedExprKind::Cast { value, .. }
                | TypedExprKind::NonNullAssert { value }
                | TypedExprKind::Narrowed { inner: value, .. }
                | TypedExprKind::EffectThen { result: value, .. }
                | TypedExprKind::Sequence { result: value, .. } => id = *value,
                _ => return Ok(id),
            }
        }
        Err(crate::typechecker::invariant_failure(
            "value wrappers form a cycle",
        ))
    }

    fn held_callable(&self, id: ExprId) -> Result<Option<usize>, CompilerFailure> {
        let id = self.peel_value_wrappers(id)?;
        let expression = self
            .ta
            .try_expr(id)
            .map_err(crate::typechecker::arena_failure)?;
        Ok(match &expression.kind {
            TypedExprKind::Closure { .. } => self.closure_nodes.get(&id).copied(),
            TypedExprKind::FunctionRef { mangled, .. } => self.named.get(mangled).copied(),
            // `new` through a class value runs the class's constructor.
            TypedExprKind::ClassValue { class } => self
                .named
                .get(&crate::mangle::extend(class, "constructor"))
                .copied(),
            TypedExprKind::GlobalRef { mangled, .. } => self.closure_globals.get(mangled).copied(),
            _ => None,
        })
    }

    /// The class `id` reads as a value (`ClassValue`).
    fn held_class(&self, id: ExprId) -> Result<Option<MangledName>, CompilerFailure> {
        let id = self.peel_value_wrappers(id)?;
        Ok(
            match &self
                .ta
                .try_expr(id)
                .map_err(crate::typechecker::arena_failure)?
                .kind
            {
                TypedExprKind::ClassValue { class } => Some(class.clone()),
                _ => None,
            },
        )
    }

    fn constructor_is_public(&self, class: &MangledName) -> bool {
        class_exported_as_value(self.declaration, class.as_str())
            && source_type_symbol(self.declaration, class).is_none_or(|symbol| {
                !matches!(
                    &symbol.kind,
                    TypeKind::Class {
                        constructor_visibility: Visibility::Private,
                        ..
                    }
                )
            })
    }
}

struct CallVisitor<'a, 'b> {
    builder: &'a mut Builder<'b>,
    caller: usize,
}

impl Visitor for CallVisitor<'_, '_> {
    fn visit_stmt(&mut self, stmt: &TypedStmt) -> Result<(), CompilerFailure> {
        let kind = &stmt.kind;
        if let TypedStmtKind::AssignField { receiver, name, .. } = kind {
            self.accessor(*receiver, &name.name, true, name.span)?;
        }
        if let TypedStmtKind::AssignIndex { receiver, .. } = kind {
            self.element(*receiver, stmt.span)?;
        }
        if let TypedStmtKind::SuperSet { owner, name, .. } = kind {
            self.super_accessor(owner, &name.name, true, stmt.span)?;
        }
        if let TypedStmtKind::Return(Some(value)) = kind
            && let Some(target) = self.builder.held_callable(*value)?
        {
            let span = self
                .builder
                .ta
                .try_expr(*value)
                .map_err(crate::typechecker::arena_failure)?
                .span;
            self.builder.add_exposure_edge(self.caller, target, span)?;
        }
        Ok(())
    }

    fn descend_into_closures(&self) -> bool {
        false
    }

    fn visit_expr(&mut self, id: ExprId, kind: &TypedExprKind) -> Result<(), CompilerFailure> {
        let span = self
            .builder
            .ta
            .try_expr(id)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        match kind {
            TypedExprKind::Call { mangled, args, .. } => self.direct_call(mangled, args, span)?,
            TypedExprKind::GenericCall { mangled, args, .. } => {
                let args = args.iter().map(|arg| arg.expr).collect::<Vec<_>>();
                self.direct_call(mangled, &args, span)?;
            }
            TypedExprKind::MethodCall {
                receiver,
                iface,
                member,
                args,
                ..
            } => self.member_call(*receiver, iface, member, args, span)?,
            TypedExprKind::SuperMethodCall {
                owner, name, args, ..
            } => {
                self.super_method_call(owner, &name.name, args, span)?;
            }
            TypedExprKind::SuperGet { owner, name } => {
                self.super_accessor(owner, &name.name, false, span)?;
            }
            TypedExprKind::GenericMethodCall {
                receiver,
                iface,
                member,
                args,
                ..
            } => {
                let args = args.iter().map(|arg| arg.expr).collect::<Vec<_>>();
                self.member_call(*receiver, iface, member, &args, span)?;
            }
            TypedExprKind::SuperCtorCall { parent, .. } => {
                let target = crate::mangle::extend(parent, "constructor");
                if let Some(&target) = self.builder.named.get(&target) {
                    self.builder.add_edge(self.caller, target, span)?;
                } else {
                    self.builder.add_unresolved(
                        self.caller,
                        span,
                        "external super-constructor target",
                    )?;
                }
            }
            TypedExprKind::CallClosure { callee, .. } => {
                if let Some(target) = self.closure_target(*callee)? {
                    self.builder.add_edge(self.caller, target, span)?;
                } else {
                    self.builder
                        .add_unresolved(self.caller, span, "dynamic closure target")?;
                }
            }
            TypedExprKind::VirtualCall { target, tool, .. } => {
                let tool_binding = ("tool".to_string(), format!("\"{tool}\""));
                let (capability, known_bindings) = match target {
                    crate::VirtualDispatch::Mcp { server } => (
                        format!("mcp.{server}"),
                        BTreeMap::from([
                            tool_binding,
                            ("transport".to_string(), "\"streamable_http\"".to_string()),
                        ]),
                    ),
                    crate::VirtualDispatch::Tools => (
                        crate::runtime::TOOLS_CAPABILITY.to_string(),
                        BTreeMap::from([tool_binding]),
                    ),
                };
                self.builder.push_effect(
                    self.caller,
                    AuthorityEffect {
                        capability: Some(capability),
                        sink: source_span(self.builder.sources, span)?,
                        known_bindings,
                        unresolved: false,
                        reason: None,
                    },
                    span,
                )?;
            }
            TypedExprKind::FieldAccess {
                receiver,
                name,
                private_name: _,
            } => {
                self.accessor(*receiver, &name.name, false, span)?;
            }
            TypedExprKind::InterfacePropertyAccess { receiver, name, .. } => {
                let ty = self.expr_type(*receiver)?;
                self.interface_property(ty, &name.name, span)?;
            }
            TypedExprKind::IndexAccess { receiver, .. }
            | TypedExprKind::PostfixUnary {
                target: PostfixTarget::Index { receiver, .. },
                ..
            } => self.element(*receiver, span)?,
            TypedExprKind::PostfixUnary {
                target: PostfixTarget::Field { receiver, name, .. },
                ..
            } => {
                self.accessor(*receiver, &name.name, false, span)?;
                self.accessor(*receiver, &name.name, true, span)?;
            }
            TypedExprKind::OptionalChain { base, parts } => {
                self.optional_chain(*base, parts)?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl<'b> CallVisitor<'_, 'b> {
    fn optional_chain(
        &mut self,
        base: ExprId,
        parts: &[TypedChainPart],
    ) -> Result<(), CompilerFailure> {
        let mut receiver_type = self
            .builder
            .ta
            .try_expr(base)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        for part in parts {
            match part {
                TypedChainPart::MethodCall {
                    iface,
                    member,
                    args,
                    result_ty,
                    span,
                    ..
                } => {
                    match member {
                        crate::Member::Named(name) => {
                            self.method_call(iface, &name.name, args, *span)?;
                        }
                        crate::Member::CallSignature(_) | crate::Member::ConstructSignature(_) => {
                            self.builder.add_unresolved(
                                self.caller,
                                *span,
                                "dynamic optional-call target",
                            )?;
                        }
                    }
                    receiver_type = result_ty.clone();
                }
                TypedChainPart::Call {
                    result_ty, span, ..
                } => {
                    self.builder.add_unresolved(
                        self.caller,
                        *span,
                        "dynamic optional-call target",
                    )?;
                    receiver_type = result_ty.clone();
                }
                TypedChainPart::Field {
                    name,
                    result_ty,
                    span,
                    ..
                } => {
                    self.accessor_for_type(&receiver_type, &name.name, false, *span)?;
                    receiver_type = result_ty.clone();
                }
                TypedChainPart::InterfaceProperty {
                    name,
                    result_ty,
                    span,
                    ..
                } => {
                    self.interface_property(&receiver_type, &name.name, *span)?;
                    receiver_type = result_ty.clone();
                }
                TypedChainPart::Index {
                    result_ty, span, ..
                } => {
                    self.element_of_type(&receiver_type, *span)?;
                    receiver_type = result_ty.clone();
                }
                TypedChainPart::NonNull { result_ty, .. }
                | TypedChainPart::Constraint { result_ty, .. } => {
                    receiver_type = result_ty.clone();
                }
            }
        }
        Ok(())
    }

    fn direct_call(
        &mut self,
        mangled: &MangledName,
        args: &[ExprId],
        span: Span,
    ) -> Result<(), CompilerFailure> {
        if crate::stdlib::security::is_check(mangled) {
            let capability = match args.first() {
                Some(arg) => match &self
                    .builder
                    .ta
                    .try_expr(*arg)
                    .map_err(crate::typechecker::arena_failure)?
                    .kind
                {
                    TypedExprKind::String(value) => Some(value.clone()),
                    _ => None,
                },
                None => None,
            };
            check_limit(
                self.builder.check_count,
                self.builder.limits.edges,
                span,
                "check",
            )?;
            self.builder.check_count += 1;
            self.builder.nodes[self.caller]
                .callable
                .checks
                .push(AuthorityCheck {
                    span: source_span(self.builder.sources, span)?,
                    capability,
                });
        }
        if let Some(&target) = self.builder.named.get(mangled) {
            return self.builder.add_edge(self.caller, target, span);
        }
        if let Some(callee) = self.builder.capability_functions.get(mangled).copied() {
            self.builder
                .add_capability_effects(self.caller, callee, args, span)?;
        } else if !self.builder.known_functions.contains(mangled) {
            self.builder
                .add_unresolved(self.caller, span, "unresolved direct call target")?;
        }
        Ok(())
    }

    fn method_call(
        &mut self,
        iface: &MangledName,
        name: &str,
        args: &[ExprId],
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let resolved = if let Some(target) = self.builder.local_method(iface, name) {
            self.builder.add_edge(self.caller, target, span)?;
            true
        } else if let Some(callee) = self.builder.capability_method(iface, name) {
            self.builder
                .add_capability_effects(self.caller, callee, args, span)?;
            true
        } else {
            self.builder.known_method(iface, name)
        };
        if !resolved {
            self.builder
                .add_unresolved(self.caller, span, "unresolved method target")?;
        } else if self.builder.method_is_dynamic(iface, name) {
            self.builder.add_unresolved(
                self.caller,
                span,
                "virtual method target may be overridden",
            )?;
        }
        Ok(())
    }

    fn super_method_call(
        &mut self,
        owner: &MangledName,
        name: &str,
        args: &[ExprId],
        span: Span,
    ) -> Result<(), CompilerFailure> {
        if let Some(&target) = self.builder.methods.get(&(owner.clone(), name.to_string())) {
            return self.builder.add_edge(self.caller, target, span);
        }
        if let Some(callee) = self
            .builder
            .capability_methods
            .get(&(owner.clone(), name.to_string()))
            .copied()
        {
            return self
                .builder
                .add_capability_effects(self.caller, callee, args, span);
        }
        if !self
            .builder
            .known_methods
            .contains(&(owner.clone(), name.to_string()))
            && !self.is_builtin_prototype_to_string(owner, name)
        {
            self.builder
                .add_unresolved(self.caller, span, "unresolved super-method target")?;
        }
        Ok(())
    }

    fn is_builtin_prototype_to_string(&self, owner: &MangledName, name: &str) -> bool {
        name == "toString"
            && (*owner == crate::mangle::prelude("Object")
                || (owner.as_str().starts_with("submilli:prelude#")
                    && self.builder.class_hierarchy.contains_key(owner)))
    }

    fn super_accessor(
        &mut self,
        owner: &MangledName,
        name: &str,
        setter: bool,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        if let Some(&target) =
            self.builder
                .accessors
                .get(&(owner.clone(), name.to_string(), setter))
        {
            return self.builder.add_edge(self.caller, target, span);
        }
        if self.builder.external_accessor_exists(owner, name, setter) {
            return self.builder.add_unresolved(
                self.caller,
                span,
                "external accessor body is not locally analyzable",
            );
        }
        self.builder
            .add_unresolved(self.caller, span, "unresolved super-accessor target")
    }

    fn closure_target(&self, id: ExprId) -> Result<Option<usize>, CompilerFailure> {
        self.builder.held_callable(id)
    }

    /// A call of an interface member: a named method, or a signature. A
    /// signature of a prelude or host binding (`Number(x)`, `new Map()`) runs
    /// its host function. Other call signatures run the closure the callee
    /// holds. A construct signature on Object, or on an error constructor,
    /// selects a constructor at runtime.
    fn member_call(
        &mut self,
        receiver: ExprId,
        iface: &MangledName,
        member: &crate::Member,
        args: &[ExprId],
        span: Span,
    ) -> Result<(), CompilerFailure> {
        match member {
            crate::Member::Named(name) => self.method_call(iface, &name.name, args, span),
            crate::Member::CallSignature(_)
                if !self.builder.is_static_value_binding(receiver)? =>
            {
                self.call_signature_call(receiver, span)
            }
            // `new` through a class read as a value runs its constructor:
            // a host or package one, too, with its capability effects.
            crate::Member::ConstructSignature(_)
                if let Some(class) = self.builder.held_class(receiver)? =>
            {
                self.direct_call(&crate::mangle::extend(&class, "constructor"), args, span)
            }
            crate::Member::ConstructSignature(_)
                if !self.builder.is_static_value_binding(receiver)?
                    && let Some(target) = self.closure_target(receiver)? =>
            {
                self.builder.add_edge(self.caller, target, span)
            }
            crate::Member::ConstructSignature(_)
                if (*iface == crate::mangle::prelude("Object")
                    || crate::runtime::prelude::error::is_constructor_interface(iface))
                    && !self.builder.is_static_value_binding(receiver)? =>
            {
                self.builder
                    .add_unresolved(self.caller, span, "dynamic constructor target")
            }
            crate::Member::CallSignature(_) | crate::Member::ConstructSignature(_) => {
                self.direct_call(&member.symbol(iface), args, span)
            }
        }
    }

    fn call_signature_call(&mut self, callee: ExprId, span: Span) -> Result<(), CompilerFailure> {
        if let Some(target) = self.closure_target(callee)? {
            self.builder.add_edge(self.caller, target, span)
        } else {
            self.builder
                .add_unresolved(self.caller, span, "dynamic closure target")
        }
    }

    fn accessor(
        &mut self,
        receiver: ExprId,
        name: &str,
        setter: bool,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let ty = self.expr_type(receiver)?;
        self.accessor_for_type(ty, name, setter, span)
    }

    fn accessor_for_type(
        &mut self,
        receiver: &Type,
        name: &str,
        setter: bool,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        self.member(
            receiver,
            Key::Named { name, setter },
            span,
            STRUCTURAL_ACCESSOR,
        )
    }

    /// A property an interface declares, in or outside an optional chain.
    fn interface_property(
        &mut self,
        receiver: &Type,
        name: &str,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        self.member(
            receiver,
            Key::Named {
                name,
                setter: false,
            },
            span,
            INTERFACE_ACCESSOR,
        )
    }

    /// `receiver[key]`, read or written.
    fn element(&mut self, receiver: ExprId, span: Span) -> Result<(), CompilerFailure> {
        let ty = self.expr_type(receiver)?;
        self.element_of_type(ty, span)
    }

    fn element_of_type(&mut self, receiver: &Type, span: Span) -> Result<(), CompilerFailure> {
        self.member(receiver, Key::Computed, span, STRUCTURAL_ACCESSOR)
    }

    /// A member of `receiver`. A class says which of its names are accessors.
    /// Any other receiver may hold a getter or a setter, unless the runtime
    /// provides all its properties.
    fn member(
        &mut self,
        receiver: &Type,
        key: Key<'_>,
        span: Span,
        reason: &str,
    ) -> Result<(), CompilerFailure> {
        let receiver = self.builder.receiver_type(receiver)?;
        let members = match receiver.peel() {
            Type::Union(members) => members.as_slice(),
            receiver => std::slice::from_ref(receiver),
        };
        let mut unresolved = false;
        for member in members {
            match (member.peel(), key) {
                (Type::ClassRef { mangled, .. }, Key::Named { name, setter }) => {
                    self.accessor_for_class(mangled, name, setter, span)?;
                }
                (member, _) => unresolved |= !is_accessor_free(member),
            }
        }
        if unresolved {
            self.builder.add_unresolved(self.caller, span, reason)?;
        }
        Ok(())
    }

    fn expr_type(&self, id: ExprId) -> Result<&'b Type, CompilerFailure> {
        Ok(&self
            .builder
            .ta
            .try_expr(id)
            .map_err(crate::typechecker::arena_failure)?
            .ty)
    }

    fn accessor_for_class(
        &mut self,
        class: &MangledName,
        name: &str,
        setter: bool,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let mut class = class.clone();
        for _ in 0..=self.builder.class_hierarchy.len() {
            if let Some(&target) =
                self.builder
                    .accessors
                    .get(&(class.clone(), name.to_string(), setter))
            {
                self.builder.add_edge(self.caller, target, span)?;
                self.builder.add_unresolved(
                    self.caller,
                    span,
                    "virtual accessor target may be overridden",
                )?;
                return Ok(());
            }
            if self.builder.external_accessor_exists(&class, name, setter) {
                self.builder.add_unresolved(
                    self.caller,
                    span,
                    "external accessor body is not locally analyzable",
                )?;
                return Ok(());
            }
            let Some(Some(parent)) = self.builder.class_hierarchy.get(&class) else {
                return Ok(());
            };
            class = parent.clone();
        }
        Ok(())
    }
}

/// How an operation names the member it reads or writes.
#[derive(Clone, Copy)]
enum Key<'k> {
    Named { name: &'k str, setter: bool },
    Computed,
}

const STRUCTURAL_ACCESSOR: &str = "structural property may invoke an accessor";
const INTERFACE_ACCESSOR: &str = "interface property may invoke an accessor";

/// Whether every value of `ty` is a primitive, an array, a byte array or a
/// function, whose properties the runtime provides.
fn is_accessor_free(ty: &Type) -> bool {
    match ty.peel() {
        Type::Array(_) | Type::Tuple(_) | Type::Uint8Array | Type::Function { .. } => true,
        ty if ty.is_regexp_match_array() => true,
        Type::Union(members) => members.iter().all(is_accessor_free),
        // `string & { tag: "id" }` holds strings only.
        Type::Intersection(members) => members.iter().any(is_accessor_free),
        ty => matches!(
            ty.primitive_behavior(),
            Type::Number
                | Type::NumberLiteral(_)
                | Type::String
                | Type::StringLiteral(_)
                | Type::Boolean
                | Type::BigInt
        ),
    }
}

fn exports(ta: &TypedAst, kind: ExportKind) -> BTreeSet<MangledName> {
    ta.exports
        .iter()
        .filter(|entry| entry.kind == kind)
        .map(|entry| entry.target.clone())
        .collect()
}

/// The functions or globals `ta` exports, except one exported only as a type
/// (`export type { f }`), which a consumer can't call or read. A name
/// `declaration.values` doesn't hold, such as a class static's, stays.
fn value_exports(
    ta: &TypedAst,
    declaration: &PackageDeclaration,
    kind: ExportKind,
) -> BTreeSet<MangledName> {
    let (type_only, values): (Vec<_>, Vec<_>) = declaration
        .values
        .values()
        .partition(|symbol| symbol.type_only);
    let mut only_types: BTreeSet<&MangledName> = type_only
        .iter()
        .map(|symbol| &symbol.mangled_name)
        .collect();
    // Two exported names may share a mangled name. One value export among them
    // is enough to reach it.
    for symbol in values {
        only_types.remove(&symbol.mangled_name);
    }
    ta.exports
        .iter()
        .filter(|entry| entry.kind == kind && !only_types.contains(&entry.public_name))
        .map(|entry| entry.target.clone())
        .collect()
}

/// Matches `{class}#static#{rest}` against `local_class_names`, scanning
/// `#static#` boundaries from right to left so both `static.ts` classes
/// (`mod:@pkg#static#Class#static#member`) and quoted members containing
/// `#static#` or overlapping `#static#static#` (`@pkg#Class#static#static#x`)
/// resolve to the owning class, while top-level symbols in `static.ts`
/// (`mod:@pkg#static#helper`) return `None`.
fn local_static_owner<'b>(
    local_class_names: &BTreeSet<&str>,
    mangled: &'b MangledName,
) -> Option<(&'b str, &'b str)> {
    let raw = mangled.as_str();
    let mut search = raw;
    while let Some((prefix, _)) = search.rsplit_once("#static#") {
        if local_class_names.contains(prefix)
            && let Some(rest) = raw
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix("#static#"))
        {
            return Some((prefix, rest));
        }
        // Keep the leading `#` of the matched `#static#` so overlapping
        // delimiters (`#static#static#`, e.g. member `"static#x"`) are not skipped.
        let Some(next) = search.get(..prefix.len().saturating_add(1)) else {
            break;
        };
        search = next;
    }
    None
}

/// Whether `mangled` has at least one non-`type_only` public export in
/// `declaration.types` (or is absent from `declaration.types`, e.g. in tests
/// that pass a partial declaration). A class exported only via `export type`
/// exposes its instance members to consumers that receive instances, but not
/// its constructor or statics.
fn class_exported_as_value(declaration: &PackageDeclaration, mangled: &str) -> bool {
    let mut found = false;
    for symbol in declaration.types.values() {
        if symbol.mangled_name.as_str() == mangled {
            if !symbol.type_only {
                return true;
            }
            found = true;
        }
    }
    !found
}

fn public_static_functions(
    declaration: &PackageDeclaration,
    exported_classes: &BTreeSet<MangledName>,
) -> BTreeSet<MangledName> {
    declaration
        .types
        .values()
        .filter(|symbol| !symbol.type_only && exported_classes.contains(&symbol.mangled_name))
        .flat_map(|symbol| {
            let TypeKind::Class {
                statics,
                static_visibility,
                static_accessors,
                ..
            } = &symbol.kind
            else {
                return Vec::new();
            };
            statics
                .keys()
                .filter(|name| static_visibility.get(*name) != Some(&Visibility::Private))
                .map(|name| crate::mangle::static_member(&symbol.mangled_name, name))
                .chain(
                    static_accessors
                        .iter()
                        .filter(|sa| {
                            !sa.accessor.private_name() && sa.visibility != Visibility::Private
                        })
                        .map(|sa| sa.function.clone()),
                )
                .collect()
        })
        .collect()
}

struct LocalStaticAccessor {
    name: String,
    is_setter: bool,
    function: MangledName,
    is_public: bool,
}

struct ExternalStaticAccessor {
    name: String,
    is_setter: bool,
    function: MangledName,
}

fn parse_static_accessor_suffix(rest: &str) -> Option<(std::borrow::Cow<'_, str>, bool)> {
    let (prop, is_setter) = if let Some(prop) = rest.strip_suffix("#<get>") {
        (prop, false)
    } else {
        (rest.strip_suffix("#<set>")?, true)
    };
    if prop.contains(crate::mangle::SEP) {
        return None;
    }
    Some((crate::mangle::unescape_segment(prop), is_setter))
}

fn declared_static_accessors<'a>(
    declaration: &'a PackageDeclaration,
    class: &MangledName,
) -> &'a [crate::StaticAccessorSig] {
    match source_type_symbol(declaration, class).map(|symbol| &symbol.kind) {
        Some(TypeKind::Class {
            static_accessors, ..
        }) => static_accessors.as_slice(),
        _ => &[],
    }
}

fn own_static_members(
    ta: &TypedAst,
    declaration: &PackageDeclaration,
    class: &crate::TypedClassDecl,
) -> (BTreeSet<String>, BTreeSet<(String, bool)>) {
    let declared = declared_static_accessors(declaration, &class.mangled_name);
    let declared_fns: BTreeSet<&MangledName> = declared.iter().map(|sa| &sa.function).collect();
    let mut static_accessors: BTreeSet<(String, bool)> = declared
        .iter()
        .filter(|sa| !sa.accessor.private_name())
        .map(|sa| {
            (
                sa.accessor.name().to_string(),
                matches!(sa.accessor, crate::AccessorSig::Setter { .. }),
            )
        })
        .collect();
    let mut statics = BTreeSet::new();
    let prefix = format!("{}#static#", class.mangled_name);
    for function in &ta.functions {
        if declared_fns.contains(&function.mangled_name) {
            continue;
        }
        let Some(rest) = function.mangled_name.as_str().strip_prefix(&prefix) else {
            continue;
        };
        if let Some((prop, is_setter)) = parse_static_accessor_suffix(rest) {
            static_accessors.insert((prop.into_owned(), is_setter));
        } else if !rest.contains(crate::mangle::SEP) {
            statics.insert(crate::mangle::unescape_segment(rest).into_owned());
        }
    }
    for global in &ta.globals {
        if let Some(rest) = global.mangled_name.as_str().strip_prefix(&prefix)
            && !rest.contains(crate::mangle::SEP)
        {
            statics.insert(crate::mangle::unescape_segment(rest).into_owned());
        }
    }
    (statics, static_accessors)
}

fn local_parent_static_accessors(
    ta: &TypedAst,
    declaration: &PackageDeclaration,
    class: &crate::TypedClassDecl,
) -> Vec<LocalStaticAccessor> {
    let declared = declared_static_accessors(declaration, &class.mangled_name);
    if !declared.is_empty() {
        return declared
            .iter()
            .map(|sa| LocalStaticAccessor {
                name: sa.accessor.name().to_string(),
                is_setter: matches!(sa.accessor, crate::AccessorSig::Setter { .. }),
                function: sa.function.clone(),
                is_public: !sa.accessor.private_name() && sa.visibility != Visibility::Private,
            })
            .collect();
    }
    let prefix = format!("{}#static#", class.mangled_name);
    ta.functions
        .iter()
        .filter_map(|function| {
            let rest = function.mangled_name.as_str().strip_prefix(&prefix)?;
            let (prop, is_setter) = parse_static_accessor_suffix(rest)?;
            let is_public = !prop.starts_with('#');
            Some(LocalStaticAccessor {
                name: prop.into_owned(),
                is_setter,
                function: function.mangled_name.clone(),
                is_public,
            })
        })
        .collect()
}

fn may_be_callable(ty: &Type, callable_interfaces: &BTreeSet<MangledName>) -> bool {
    match ty.peel() {
        Type::Function { .. } => true,
        Type::InterfaceRef { mangled, .. } => callable_interfaces.contains(mangled),
        // `(() => void) & { tag: string }` is callable.
        Type::Union(members) | Type::Intersection(members) => members
            .iter()
            .any(|member| may_be_callable(member, callable_interfaces)),
        _ => false,
    }
}

fn source_type_symbol<'a>(
    declaration: &'a PackageDeclaration,
    mangled: &MangledName,
) -> Option<&'a crate::TypeSymbol> {
    declaration
        .types
        .values()
        .find(|symbol| &symbol.mangled_name == mangled)
        .or_else(|| declaration.type_symbol(mangled))
}

struct PackageClass<'a> {
    name: MangledName,
    methods: &'a BTreeMap<String, crate::MethodSig>,
    statics: &'a BTreeMap<String, crate::MethodSig>,
    static_accessors: &'a [crate::StaticAccessorSig],
    parent: Option<MangledName>,
}

struct ExternalClassSurface {
    methods: Vec<String>,
    accessors: Vec<(String, bool)>,
    function_fields: Vec<String>,
    statics: Vec<String>,
    static_accessors: Vec<ExternalStaticAccessor>,
    static_function_fields: Vec<String>,
    parent: Option<MangledName>,
}

impl ExternalClassSurface {
    fn member_count(&self) -> usize {
        self.methods
            .len()
            .saturating_add(self.accessors.len())
            .saturating_add(self.function_fields.len())
            .saturating_add(self.statics.len())
            .saturating_add(self.static_accessors.len())
            .saturating_add(self.static_function_fields.len())
    }
}

struct InheritedNames {
    methods: BTreeSet<String>,
    accessors: BTreeSet<(String, bool)>,
    statics: BTreeSet<String>,
    static_accessors: BTreeSet<(String, bool)>,
    fields: BTreeSet<String>,
}

impl InheritedNames {
    fn has_static_accessor(&self, name: &str) -> bool {
        self.static_accessors.iter().any(|(prop, _)| prop == name)
    }
}

fn external_class_surface(
    symbol: &crate::TypeSymbol,
    callable_interfaces: &BTreeSet<MangledName>,
) -> Option<ExternalClassSurface> {
    let TypeKind::Class {
        fields,
        methods,
        method_visibility,
        accessors,
        statics,
        static_visibility,
        static_fields,
        static_accessors,
        extends,
        ..
    } = &symbol.kind
    else {
        return None;
    };
    Some(ExternalClassSurface {
        methods: methods
            .keys()
            .filter(|name| method_visibility.get(*name) != Some(&Visibility::Private))
            .cloned()
            .collect(),
        accessors: accessors
            .iter()
            .filter(|accessor| {
                !accessor.private_name()
                    && fields
                        .get(accessor.name())
                        .is_none_or(|field| field.visibility != Visibility::Private)
            })
            .map(|accessor| match accessor {
                crate::AccessorSig::Getter { name, .. } => (name.clone(), false),
                crate::AccessorSig::Setter { name, .. } => (name.clone(), true),
            })
            .collect(),
        function_fields: fields
            .iter()
            .filter(|(_, field)| {
                field.visibility != Visibility::Private
                    && may_be_callable(&field.ty, callable_interfaces)
            })
            .map(|(name, _)| name.clone())
            .collect(),
        statics: statics
            .keys()
            .filter(|name| static_visibility.get(*name) != Some(&Visibility::Private))
            .cloned()
            .collect(),
        static_accessors: static_accessors
            .iter()
            .filter(|sa| !sa.accessor.private_name() && sa.visibility != Visibility::Private)
            .map(|sa| ExternalStaticAccessor {
                name: sa.accessor.name().to_string(),
                is_setter: matches!(sa.accessor, crate::AccessorSig::Setter { .. }),
                function: sa.function.clone(),
            })
            .collect(),
        static_function_fields: static_fields
            .iter()
            .filter(|(_, field)| {
                field.visibility != Visibility::Private
                    && may_be_callable(&field.ty, callable_interfaces)
            })
            .map(|(name, _)| name.clone())
            .collect(),
        parent: extends.as_ref().map(|extends| extends.parent.clone()),
    })
}

fn package_classes(declaration: &PackageDeclaration) -> Vec<PackageClass<'_>> {
    declaration
        .runtime_types
        .values()
        .chain(declaration.types.values())
        .filter_map(|symbol| {
            if let TypeKind::Class {
                methods,
                statics,
                static_accessors,
                extends,
                ..
            } = &symbol.kind
            {
                Some(PackageClass {
                    name: symbol.mangled_name.clone(),
                    methods,
                    statics,
                    static_accessors,
                    parent: extends.as_ref().map(|parent| parent.parent.clone()),
                })
            } else {
                None
            }
        })
        .collect()
}

fn source_span(sources: &Sources, span: Span) -> Result<AuthoritySpan, CompilerFailure> {
    let source = sources.get(span.file).ok_or_else(|| {
        crate::typechecker::invariant_failure("authority span names an unregistered source")
    })?;
    let (start_line, start_column) = source
        .line_index()
        .line_col(span.start)
        .map_err(|_| crate::typechecker::invariant_failure("authority span start is invalid"))?;
    let (end_line, end_column) = source
        .line_index()
        .line_col(span.end)
        .map_err(|_| crate::typechecker::invariant_failure("authority span end is invalid"))?;
    Ok(AuthoritySpan {
        path: source.path.as_str().to_string(),
        start: AuthorityPosition {
            byte: span.start,
            line: start_line,
            column: start_column,
        },
        end: AuthorityPosition {
            byte: span.end,
            line: end_line,
            column: end_column,
        },
    })
}

fn limit(span: Span, message: String) -> CompilerFailure {
    CompilerFailure::Limit {
        stage: CompilerStage::Infer,
        span: Some(span),
        message,
        help: vec![
            "split the package into smaller modules or reduce generated call sites".to_string(),
        ],
    }
}

fn check_limit(
    current: usize,
    maximum: usize,
    span: Span,
    subject: &str,
) -> Result<(), CompilerFailure> {
    if current < maximum {
        return Ok(());
    }
    Err(limit(
        span,
        format!("authority analysis exceeds the {subject} limit of {maximum}"),
    ))
}

fn checked_authority_budget(
    current: usize,
    additional: usize,
    maximum: usize,
    span: Span,
    subject: &str,
) -> Result<usize, CompilerFailure> {
    let Some(next) = current.checked_add(additional) else {
        return Err(limit(
            span,
            format!("authority analysis {subject} count overflows the platform limit"),
        ));
    };
    if next > maximum {
        return Err(limit(
            span,
            format!("authority analysis exceeds the {subject} limit of {maximum}"),
        ));
    }
    Ok(next)
}

fn edge_key(
    edge: &RawEdge,
    nodes: &[Node],
) -> (String, AuthoritySpan, Option<String>, bool, Option<String>) {
    (
        nodes[edge.caller].callable.id.clone(),
        edge.span.clone(),
        edge.target.map(|target| nodes[target].callable.id.clone()),
        edge.unresolved,
        edge.reason.clone(),
    )
}

fn adjacency(count: usize, edges: &[RawEdge]) -> Vec<Vec<(usize, usize)>> {
    let mut adjacency = vec![Vec::new(); count];
    for (edge_index, edge) in edges.iter().enumerate() {
        if let Some(target) = edge.target {
            adjacency[edge.caller].push((target, edge_index));
        }
    }
    adjacency
}

fn component_dag(
    component_of: &[usize],
    component_count: usize,
    edges: &[RawEdge],
) -> (Vec<BTreeSet<usize>>, Vec<usize>) {
    let mut component_edges = vec![BTreeSet::new(); component_count];
    let mut indegree = vec![0usize; component_count];
    for edge in edges {
        let Some(target) = edge.target else {
            continue;
        };
        let caller_component = component_of[edge.caller];
        let target_component = component_of[target];
        if caller_component != target_component
            && component_edges[caller_component].insert(target_component)
        {
            indegree[target_component] = indegree[target_component].saturating_add(1);
        }
    }
    let mut ready = indegree
        .iter()
        .enumerate()
        .filter_map(|(component, degree)| (*degree == 0).then_some(component))
        .collect::<BTreeSet<_>>();
    let mut topo = Vec::with_capacity(component_count);
    while let Some(component) = ready.pop_first() {
        topo.push(component);
        for target in component_edges[component].iter().copied() {
            indegree[target] = indegree[target].saturating_sub(1);
            if indegree[target] == 0 {
                ready.insert(target);
            }
        }
    }
    (component_edges, topo)
}

fn strongly_connected_components(
    adjacency: &[Vec<(usize, usize)>],
) -> (Vec<usize>, Vec<Vec<usize>>) {
    let mut seen = vec![false; adjacency.len()];
    let mut finish = Vec::with_capacity(adjacency.len());
    for start in 0..adjacency.len() {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0usize)];
        while let Some((node, next)) = stack.last_mut() {
            if let Some((target, _)) = adjacency[*node].get(*next) {
                *next = next.saturating_add(1);
                if !seen[*target] {
                    seen[*target] = true;
                    stack.push((*target, 0));
                }
            } else {
                finish.push(*node);
                stack.pop();
            }
        }
    }
    let mut reverse = vec![Vec::new(); adjacency.len()];
    for (caller, targets) in adjacency.iter().enumerate() {
        for (target, _) in targets {
            reverse[*target].push(caller);
        }
    }
    reverse
        .iter_mut()
        .for_each(|sources| sources.sort_unstable());
    let mut component_of = vec![usize::MAX; adjacency.len()];
    let mut components = Vec::new();
    for start in finish.into_iter().rev() {
        if component_of[start] != usize::MAX {
            continue;
        }
        let component = components.len();
        let mut members = Vec::new();
        let mut pending = vec![start];
        component_of[start] = component;
        while let Some(node) = pending.pop() {
            members.push(node);
            for source in reverse[node].iter().rev().copied() {
                if component_of[source] == usize::MAX {
                    component_of[source] = component;
                    pending.push(source);
                }
            }
        }
        members.sort_unstable();
        components.push(members);
    }
    (component_of, components)
}

fn witness(
    root: usize,
    effect: &AuthorityEffect,
    adjacency: &[Vec<(usize, usize)>],
    edges: &[RawEdge],
    nodes: &[Node],
    work: &mut usize,
    maximum_work: usize,
) -> Result<Vec<AuthorityWitnessStep>, CompilerFailure> {
    if nodes[root]
        .callable
        .direct_effects
        .binary_search(effect)
        .is_ok()
    {
        return Ok(Vec::new());
    }
    let traversal_bound = nodes.len().checked_add(edges.len()).ok_or_else(|| {
        limit(
            nodes[root].raw_span,
            "authority witness-work count overflows the platform limit".to_string(),
        )
    })?;
    *work = checked_authority_budget(
        *work,
        traversal_bound,
        maximum_work,
        nodes[root].raw_span,
        "witness work",
    )?;
    let mut previous: Vec<Option<(usize, usize)>> = vec![None; nodes.len()];
    let mut seen = BTreeSet::from([root]);
    let mut pending = VecDeque::from([root]);
    let mut found = None;
    while let Some(node) = pending.pop_front() {
        for (target, edge_index) in &adjacency[node] {
            if !seen.insert(*target) {
                continue;
            }
            previous[*target] = Some((node, *edge_index));
            if nodes[*target]
                .callable
                .direct_effects
                .binary_search(effect)
                .is_ok()
            {
                found = Some(*target);
                break;
            }
            pending.push_back(*target);
        }
        if found.is_some() {
            break;
        }
    }
    let Some(mut current) = found else {
        return Ok(Vec::new());
    };
    let mut path = Vec::new();
    while current != root {
        let Some((caller, edge_index)) = previous[current] else {
            return Ok(Vec::new());
        };
        path.push(AuthorityWitnessStep {
            caller: nodes[caller].callable.id.clone(),
            target: nodes[current].callable.id.clone(),
            span: edges[edge_index].span.clone(),
        });
        current = caller;
    }
    path.reverse();
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ModulePath, PackageSourceModule, Param, Type, ValueKind, ValueSymbol, compile_package,
    };

    fn compile(modules: &[(&str, &str)]) -> AuthorityMap {
        compile_with_dependencies(modules, &[])
    }

    fn compile_with_dependencies(
        modules: &[(&str, &str)],
        dependencies: &[&PackageDeclaration],
    ) -> AuthorityMap {
        let modules = modules
            .iter()
            .map(|(path, source)| PackageSourceModule {
                path: ModulePath::from(*path),
                source,
            })
            .collect::<Vec<_>>();
        compile_package(
            "@test/authority",
            ModulePath::from("lib"),
            &modules,
            dependencies,
        )
        .unwrap_or_else(|diagnostics| panic!("compile failed: {diagnostics:#?}"))
        .authority_map
    }

    #[test]
    fn check_sites_are_facts_without_authorization_verdicts() {
        let source = r#"
import { get } from "submilli:http";
import { check as authorize } from "submilli:security";
/** Read. @capability pied-piper.read {} */
export function checked(): void { authorize("pied-piper.read", {}); get("https://example.com"); }
/** Read. @capability pied-piper.read {} */
export function swallowed(): void { try { authorize("pied-piper.read", {}); } catch {} get("https://example.com"); }
export function unchecked(): void { get("https://example.com"); }
"#;
        let compiled = compile_package(
            "@test/authority",
            ModulePath::from("lib"),
            &[PackageSourceModule {
                path: ModulePath::from("lib"),
                source,
            }],
            &[],
        )
        .unwrap();
        assert!(
            compiled
                .warnings
                .iter()
                .all(|warning| !warning.message.contains("public route")
                    && !warning.message.contains("successful direct")
                    && !warning.message.contains("cannot prove"))
        );
        for name in ["checked", "swallowed"] {
            let callable = compiled
                .authority_map
                .callables
                .iter()
                .find(|c| c.name == name)
                .unwrap();
            assert_eq!(callable.checks.len(), 1);
            assert_eq!(
                callable.checks[0].capability.as_deref(),
                Some("pied-piper.read")
            );
            assert_eq!(callable.checks[0].span.path, "lib");
        }
        let json = serde_json::to_value(&compiled.authority_map).unwrap();
        assert!(json["routes"].as_array().unwrap().iter().all(|route| {
            route["effects"]
                .as_array()
                .unwrap()
                .iter()
                .all(|effect| effect.get("guard").is_none())
        }));
    }

    fn route<'a>(map: &'a AuthorityMap, suffix: &str) -> &'a AuthorityRoute {
        map.routes
            .iter()
            .find(|route| route.callable.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing route ending in {suffix}: {:#?}", map.routes))
    }

    #[test]
    fn direct_and_recursive_helpers_propagate_one_http_effect_with_a_witness() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:http";
                function first(url: string): void { second(url); }
                function second(url: string): void { if (url !== "") { first(""); } get(url); }
                export function fetch(): void { first("https://example.com/data"); }
            "#,
        )]);
        let route = route(&map, "#fetch");
        let effect = route
            .effects
            .iter()
            .find(|effect| effect.effect.capability.as_deref() == Some("http.get"))
            .expect("transitive HTTP effect");
        assert_eq!(effect.witness.len(), 2, "{effect:#?}");
        assert!(effect.witness[0].target.ends_with("#first"));
        assert!(effect.witness[1].target.ends_with("#second"));
    }

    /// The typed `llm.call<T>` and the text form `llm.text` are both tagged
    /// `@capability llm.call`, and the type argument rides in the call's type
    /// descriptor rather than in a compiler-only function, so both record the
    /// same effect.
    #[test]
    fn typed_call_and_text_record_the_same_llm_call_capability_effect() {
        let map = compile(&[(
            "lib",
            r#"
                import llm from "submilli:llm";
                interface Verdict { label: string; }
                export function typed(): boolean { return llm.call<Verdict>("m", "p").ok; }
                export function untyped(): boolean { return llm.text("m", "p").ok; }
            "#,
        )]);
        for name in ["#typed", "#untyped"] {
            let route = route(&map, name);
            assert!(
                route
                    .effects
                    .iter()
                    .any(|effect| effect.effect.capability.as_deref() == Some("llm.call")),
                "{name} lost its llm.call effect: {:#?}",
                route.effects
            );
        }
    }

    #[test]
    fn root_reexport_is_public_but_unreachable_private_helper_is_not_a_route() {
        let map = compile(&[
            ("lib", "export { send } from \"./internal\";"),
            (
                "internal",
                r#"
                    import { get } from "submilli:secrets";
                    export function send(): void { get("TOKEN"); }
                    function hidden(): void { get("HIDDEN"); }
                "#,
            ),
        ]);
        assert!(
            map.routes
                .iter()
                .any(|route| route.callable.ends_with("#send"))
        );
        assert!(
            !map.routes
                .iter()
                .any(|route| route.callable.ends_with("#hidden"))
        );
        assert!(route(&map, "#send").effects.iter().any(|effect| {
            effect.effect.capability.as_deref() == Some("secrets.get")
                && effect.effect.known_bindings.get("name") == Some(&"\"TOKEN\"".to_string())
        }));
    }

    #[test]
    fn literal_http_request_method_is_bound_uppercase() {
        let map = compile(&[(
            "lib",
            r#"
                import { request } from "submilli:http";
                export function run(): void {
                    request("post", "https://example.com/v1");
                }
            "#,
        )]);
        let route = route(&map, "#run");
        assert!(
            route.effects.iter().any(|effect| {
                effect.effect.capability.as_deref() == Some("http.request")
                    && effect
                        .effect
                        .known_bindings
                        .get("method")
                        .map(String::as_str)
                        == Some("\"POST\"")
                    && effect.effect.known_bindings.get("host").map(String::as_str)
                        == Some("\"example.com\"")
            }),
            "{:?}",
            route.effects
        );
    }

    #[test]
    fn dynamic_closure_is_an_explicit_uncertainty_and_http_method_unbound() {
        let map = compile(&[(
            "lib",
            r#"
                import { request } from "submilli:http";
                export function run(method: string, callback: () => void): void {
                    callback();
                    request(method, "https://example.com/v1");
                }
            "#,
        )]);
        let route = route(&map, "#run");
        assert!(route.effects.iter().any(|effect| {
            effect.effect.capability.as_deref() == Some("http.request")
                && !effect.effect.known_bindings.contains_key("method")
        }));
        assert!(route.effects.iter().any(|effect| {
            effect.effect.capability.is_none()
                && effect.effect.reason.as_deref() == Some("dynamic closure target")
        }));
        assert!(
            map.edges
                .iter()
                .any(|edge| edge.unresolved && edge.target.is_none())
        );
    }

    #[test]
    fn static_filesystem_mcp_and_tagged_dependency_sinks_are_reported() {
        let dependency_source = [PackageSourceModule {
            path: ModulePath::from("lib"),
            source: r#"
                /** @capability vendor.send { queue: $queue } */
                export function send(queue: string): void {}
            "#,
        }];
        let dependency = compile_package(
            "@vendor/queue",
            ModulePath::from("lib"),
            &dependency_source,
            &[],
        )
        .expect("dependency compiles")
        .declaration;

        let mut mcp = PackageDeclaration::with_package("@mcp/issues");
        mcp.virtual_dispatch = Some(crate::VirtualDispatch::Mcp {
            server: "issues".to_string(),
        });
        mcp.values.insert(
            "create".to_string(),
            ValueSymbol {
                name: "create".to_string(),
                mangled_name: crate::mangle::package_symbol("@mcp/issues", "create"),
                declaration_span: Span::at(crate::FileId::MCP),
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: Default::default(),
                    params: vec![Param::new("title", Type::String)],
                    ret: Type::Unknown,
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );

        let map = compile_with_dependencies(
            &[(
                "lib",
                r#"
                    import { readText } from "submilli:fs";
                    import issues from "@mcp/issues";
                    import { send } from "@vendor/queue";
                    export class Client {
                        static run(): void {
                            readText("/workspace/input.txt");
                            issues.create("bug");
                            send("urgent");
                        }
                    }
                "#,
            )],
            &[&dependency, &mcp],
        );
        let route = map
            .routes
            .iter()
            .find(|route| route.callable.contains("#static#run"))
            .expect("public static route");
        let capabilities = route
            .effects
            .iter()
            .filter_map(|effect| effect.effect.capability.as_deref())
            .collect::<BTreeSet<_>>();
        assert!(capabilities.contains("fs.read"), "{capabilities:?}");
        assert!(capabilities.contains("mcp.issues"), "{capabilities:?}");
        assert!(capabilities.contains("vendor.send"), "{capabilities:?}");
    }

    #[test]
    fn accessor_reads_and_writes_link_to_getter_and_setter_bodies() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Vault {
                    get secret(): string { return get("READ_SECRET")!; }
                    set secret(value: string) { get("WRITE_SECRET"); }
                }
                export function run(): string {
                    const vault = new Vault();
                    vault.secret = "replacement";
                    return vault.secret;
                }
            "#,
        )]);
        let route = route(&map, "#run");
        let names = route
            .effects
            .iter()
            .filter_map(|effect| effect.effect.known_bindings.get("name"))
            .collect::<BTreeSet<_>>();
        assert!(names.contains(&"\"READ_SECRET\"".to_string()), "{names:?}");
        assert!(names.contains(&"\"WRITE_SECRET\"".to_string()), "{names:?}");
        assert_eq!(
            route
                .effects
                .iter()
                .filter(|effect| effect.effect.capability.is_some())
                .count(),
            2,
            "{route:#?}"
        );
    }

    #[test]
    fn implicit_constructor_includes_parent_initialization_effects() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Base { constructor() { get("PARENT"); } }
                class Child extends Base {}
                export function run(): void { new Child(); }
            "#,
        )]);
        assert!(route(&map, "#run").effects.iter().any(|effect| {
            effect.effect.capability.as_deref() == Some("secrets.get")
                && effect.effect.known_bindings.get("name") == Some(&"\"PARENT\"".to_string())
        }));
    }

    #[test]
    fn virtual_dispatch_is_uncertain_and_inherited_public_methods_are_routes() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                export class Base {
                    run(): void {}
                }
                class Child extends Base { run(): void { get("OVERRIDE"); } }
                class Hidden {
                    static readonly action: (() => void) | null = (): void => { get("STATIC"); };
                    inherited(): void { get("INHERITED"); }
                }
                export class Exposed extends Hidden {}
                export function dispatch(value: Base): void { value.run(); }
            "#,
        )]);
        assert!(route(&map, "#dispatch").effects.iter().any(|effect| {
            effect.effect.reason.as_deref() == Some("virtual method target may be overridden")
        }));
        assert!(route(&map, "#inherited").effects.iter().any(|effect| {
            effect.effect.known_bindings.get("name") == Some(&"\"INHERITED\"".to_string())
        }));
        assert!(
            map.routes.iter().any(|route| {
                route.effects.iter().any(|effect| {
                    effect.effect.known_bindings.get("name") == Some(&"\"STATIC\"".to_string())
                        || effect.effect.reason.as_deref()
                            == Some("static function field target is not directly recoverable")
                })
            }),
            "{map:#?}"
        );
    }

    #[test]
    fn exported_and_returned_function_values_become_public_routes() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                function helper(): void { get("ALIAS"); }
                export const alias = helper;
                function nested(): () => void {
                    return () => { get("RETURNED"); };
                }
                export function make(): () => () => void { return nested; }
                export const expressionMake = (): (() => void) =>
                    () => { get("EXPRESSION"); };
                function choose(): (() => void) | null {
                    return () => { get("INDIRECT"); };
                }
                export const indirect: (() => void) | null = choose();
            "#,
        )]);
        assert!(route(&map, "#helper").effects.iter().any(|effect| {
            effect.effect.known_bindings.get("name") == Some(&"\"ALIAS\"".to_string())
        }));
        assert!(map.routes.iter().any(|route| {
            route.callable.starts_with("closure:")
                && route.effects.iter().any(|effect| {
                    effect.effect.known_bindings.get("name") == Some(&"\"RETURNED\"".to_string())
                })
        }));
        assert!(map.routes.iter().any(|route| {
            route.callable.starts_with("closure:")
                && route.effects.iter().any(|effect| {
                    effect.effect.known_bindings.get("name") == Some(&"\"EXPRESSION\"".to_string())
                })
        }));
        assert!(map.routes.iter().any(|route| {
            route.callable.starts_with("global-function:")
                && route.effects.iter().any(|effect| {
                    effect.effect.reason.as_deref()
                        == Some("function-valued global target is not directly recoverable")
                })
        }));
    }

    #[test]
    fn rebindable_function_globals_remain_uncertain() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                let handler: () => void = (): void => {};
                export function install(): void {
                    handler = (): void => { get("REBOUND"); };
                }
                export function run(): void { handler(); }
            "#,
        )]);
        assert!(route(&map, "#run").effects.iter().any(|effect| {
            effect.effect.reason.as_deref() == Some("function-valued global may be rebound")
        }));
    }

    #[test]
    fn inherited_mutable_static_function_preserves_effects_and_rebindability() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Base {
                    static run: () => void = (): void => { get("BASE_SECRET"); };
                }
                export class Sub extends Base {}
                const alias: () => void = Sub.run;
                Sub.run = (): void => { get("SUB_SECRET"); };
                export function invoke(): void { Sub.run(); }
                export function callAlias(): void { alias(); }
            "#,
        )]);
        let sub_nodes: Vec<_> = map
            .callables
            .iter()
            .filter(|c| c.id.ends_with("#Sub#static#run"))
            .collect();
        assert_eq!(
            sub_nodes.len(),
            1,
            "inherited static must not create duplicate authority nodes: {sub_nodes:#?}"
        );
        let has_secret = |route: &AuthorityRoute, name: &str| {
            let expected = format!("\"{name}\"");
            route.effects.iter().any(|effect| {
                effect.effect.capability.as_deref() == Some("secrets.get")
                    && effect.effect.known_bindings.get("name").map(String::as_str)
                        == Some(expected.as_str())
            })
        };
        let invoke = route(&map, "#invoke");
        assert!(
            has_secret(invoke, "BASE_SECRET"),
            "calling Sub.run() must propagate Base.run's secret effect: {invoke:#?}"
        );
        assert!(
            has_secret(invoke, "SUB_SECRET"),
            "calling Sub.run() must retain top-level reassigned secret effect: {invoke:#?}"
        );
        assert!(
            invoke.effects.iter().any(|effect| {
                effect.effect.reason.as_deref() == Some("function-valued global may be rebound")
            }),
            "calling Sub.run() must mark the mutable inherited static as rebindable: {invoke:#?}"
        );
        let sub_route = route(&map, "#Sub#static#run");
        assert!(
            has_secret(sub_route, "BASE_SECRET") && has_secret(sub_route, "SUB_SECRET"),
            "exported Sub.run must expose both inherited and reassigned effects: {sub_route:#?}"
        );
        let alias_route = route(&map, "#callAlias");
        assert!(
            has_secret(alias_route, "BASE_SECRET"),
            "calling a top-level alias of Sub.run must propagate Base.run's secret effect: {alias_route:#?}"
        );

        // Exported subclass reassigning an `unknown`-typed inherited static to a
        // closure exposes a public route even when the parent holds a non-callable.
        let unknown_reassigned = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Base {
                    static run: unknown = 1;
                }
                export class Sub extends Base {}
                Sub.run = (): void => { get("UNKNOWN_SUB_SECRET"); };
            "#,
        )]);
        let unknown_sub_route = route(&unknown_reassigned, "#Sub#static#run");
        assert!(
            has_secret(unknown_sub_route, "UNKNOWN_SUB_SECRET"),
            "exported unknown-typed inherited static reassigned to a closure must be public: {unknown_sub_route:#?}"
        );

        // Top-level alias of an `unknown`-typed inherited static initialized to
        // a closure on the base must expose the base closure's effects.
        let unknown_alias = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Base {
                    static run: unknown = (): void => { get("UNKNOWN_BASE_SECRET"); };
                }
                class Sub extends Base {}
                export const exposed: unknown = Sub.run;
            "#,
        )]);
        let exposed_route = route(&unknown_alias, "#Sub#static#run");
        assert!(
            has_secret(exposed_route, "UNKNOWN_BASE_SECRET"),
            "exported alias of unknown-typed inherited static must expose base closure's secret effect: {exposed_route:#?}"
        );
    }

    #[test]
    fn public_instance_function_fields_are_routes() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Base {
                    readonly inherited: (() => void) | null = (): void => { get("INHERITED_FIELD"); };
                }
                export class Child extends Base {
                    own: () => void = (): void => { get("OWN_FIELD"); };
                }
            "#,
        )]);
        for binding in ["\"INHERITED_FIELD\"", "\"OWN_FIELD\""] {
            assert!(map.routes.iter().any(|route| {
                route.effects.iter().any(|effect| {
                    effect.effect.known_bindings.get("name") == Some(&binding.to_string())
                })
            }));
        }
        assert!(map.routes.iter().any(|route| {
            route.effects.iter().any(|effect| {
                effect.effect.reason.as_deref() == Some("public function field may be reassigned")
            })
        }));
    }

    #[test]
    fn optional_inherited_accessor_links_to_the_getter() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                class Base { get secret(): string { return get("OPTIONAL")!; } }
                export class Child extends Base {}
                export function read(child: Child | null): string {
                    return child?.secret ?? "";
                }
            "#,
        )]);
        assert!(route(&map, "#read").effects.iter().any(|effect| {
            effect.effect.known_bindings.get("name") == Some(&"\"OPTIONAL\"".to_string())
        }));
    }

    /// A getter can run behind a property read, an element read or an interface
    /// read alike, so each form of the read reports it.
    #[test]
    fn every_form_of_a_structural_read_may_invoke_an_accessor() {
        const STRUCTURAL: &str = "structural property may invoke an accessor";
        let map = compile(&[(
            "lib",
            r#"
                import llm from "submilli:llm";
                export interface Options { notify: string[]; name: string }
                export type Fields = { [key: string]: unknown };
                export type Tree = { [key: string]: Tree | string };

                export function hostAlias(): boolean { return llm.text("m", "p").ok; }
                export function recursiveAlias(tree: Tree): unknown { return tree["a"]; }

                export function element(r: Record<string, unknown>): unknown { return r["x"]; }
                export function elementOfAlias(r: Fields): unknown { return r["x"]; }
                export function elementOfOptional(r: Fields | undefined): unknown { return r?.["x"]; }
                export function elementOfNullable(r: Fields | null): unknown { return r?.["x"]; }
                export function elementWrite(r: Fields): void { r["x"] = 1; }

                export function property(o: Options): string { return o.name; }
                export function propertyOfOptional(o: Options | undefined): string | undefined { return o?.name; }

                export function matchIndex(m: RegExpExecArray): number { return m.index; }
                export function matchIndexChained(m: RegExpExecArray | null): number { return m?.index ?? 0; }

                export function arrayElement(a: string[]): string { return a[0]!; }
                export function arrayLength(a: string[]): number { return a.length; }
                export function arrayLengthChained(a: string[] | null): number { return a?.length ?? 0; }
                export function textLength(s: string): number { return s.length; }
                export function textLengthChained(s: string | null): number { return s?.length ?? 0; }
                export function bytesElement(b: Uint8Array): number { return b[0]!; }

                export function matchElement(m: RegExpExecArray): string { return m[0]!; }
                export function matchLength(m: RegExpExecArray): number { return m.length; }
                export function functionLength(f: () => void): number { return f.length; }

                export class Leaky { get secret(): string { return "s"; } plain: string = ""; }
                export class Other { secret: string = ""; }
                export function className(c: Leaky): string { return c.plain; }
                export function classUnion(c: Leaky | Other): string { return c.secret; }
                export function classElement<K extends keyof Leaky>(c: Leaky, k: K): unknown { return c[k]; }
                export function genericElement<T, K extends keyof T>(c: T, k: K): T[K] { return c[k]; }
                export function unionElement(r: Record<string, string> | string[]): unknown { return Array.isArray(r) ? r[0] : r["x"]; }
                export function unionProperty(c: Other | { secret: string }): string { return c.secret; }

                export function nested(o: Options): number { return o.notify.length; }
                export function nestedChained(o: Options | null): number { return o?.notify.length ?? 0; }
            "#,
        )]);
        let reasons = |name: &str| -> Vec<String> {
            route(&map, name)
                .effects
                .iter()
                .filter_map(|effect| effect.effect.reason.clone())
                .collect()
        };
        for name in [
            "#hostAlias",
            "#recursiveAlias",
            "#element",
            "#elementOfAlias",
            "#elementOfOptional",
            "#elementOfNullable",
            "#elementWrite",
            "#property",
            "#propertyOfOptional",
            "#nested",
            "#nestedChained",
            "#classElement",
            "#genericElement",
            "#unionElement",
            "#unionProperty",
        ] {
            assert_eq!(reasons(name), [STRUCTURAL], "{name}");
        }
        assert_eq!(
            reasons("#classUnion"),
            ["virtual accessor target may be overridden"]
        );
        for name in [
            "#arrayElement",
            "#arrayLength",
            "#arrayLengthChained",
            "#textLength",
            "#textLengthChained",
            "#bytesElement",
            "#matchElement",
            "#matchIndex",
            "#matchIndexChained",
            "#matchLength",
            "#functionLength",
            "#className",
        ] {
            assert_eq!(reasons(name), Vec::<String>::new(), "{name}");
        }
    }

    #[test]
    fn known_direct_interface_methods_are_not_uncertain() {
        let map = compile(&[(
            "lib",
            r#"
                export function append(): number {
                    const values = [1];
                    values.push(2);
                    return values.length;
                }
            "#,
        )]);
        assert!(route(&map, "#append").effects.is_empty(), "{map:#?}");
    }

    #[test]
    fn optional_chain_advances_after_calls_and_structural_properties_are_uncertain() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                export class Vault {
                    get secret(): string { return get("CHAINED")!; }
                }
                export class Factory { make(): Vault { return new Vault(); } }
                export interface Shaped { readonly property: string; }
                export function read(factory: Factory | null): string {
                    return factory?.make().secret ?? "";
                }
                export function readShaped(value: Shaped): string {
                    return value.property;
                }
            "#,
        )]);
        assert!(route(&map, "#read").effects.iter().any(|effect| {
            effect.effect.known_bindings.get("name") == Some(&"\"CHAINED\"".to_string())
        }));
        assert!(route(&map, "#readShaped").effects.iter().any(|effect| {
            effect.effect.reason.as_deref() == Some("structural property may invoke an accessor")
        }));
    }

    #[test]
    fn external_inheritance_surfaces_and_super_calls_are_uncertain() {
        let dependency_source = [PackageSourceModule {
            path: ModulePath::from("lib"),
            source: r#"
                export class Parent {
                    constructor() {}
                    /** @capability vendor.send { queue: $queue, region: "us" } */
                    send(queue: string): void {}
                    inherited(): void {}
                    get visible(): string { return "visible"; }
                    private get hidden(): string { return "hidden"; }
                }
            "#,
        }];
        let dependency = compile_package(
            "@vendor/base",
            ModulePath::from("lib"),
            &dependency_source,
            &[],
        )
        .expect("dependency compiles")
        .declaration;
        let map = compile_with_dependencies(
            &[(
                "lib",
                r#"
                    import { Parent } from "@vendor/base";
                    export class Child extends Parent {
                        constructor() { super(); }
                    }
                    export function read(parent: Parent): string { return parent.visible; }
                "#,
            )],
            &[&dependency],
        );
        assert!(map.routes.iter().any(|route| {
            route.callable.starts_with("inherited:")
                && route.effects.iter().any(|effect| {
                    effect.effect.reason.as_deref()
                        == Some("external inherited member body is not locally analyzable")
                })
        }));
        assert!(map.routes.iter().any(|route| {
            route.callable.starts_with("inherited:")
                && route.effects.iter().any(|effect| {
                    effect.effect.capability.as_deref() == Some("vendor.send")
                        && effect.effect.unresolved
                        && effect.effect.known_bindings.get("region") == Some(&"\"us\"".to_string())
                })
        }));
        assert!(
            !map.routes
                .iter()
                .any(|route| route.callable.contains("hidden"))
        );
        assert!(route(&map, "#constructor").effects.iter().any(|effect| {
            effect.effect.reason.as_deref() == Some("external super-constructor target")
        }));
        assert!(route(&map, "#read").effects.iter().any(|effect| {
            effect.effect.reason.as_deref()
                == Some("external accessor body is not locally analyzable")
        }));
    }

    #[test]
    fn analysis_limits_are_typed_compiler_failures_with_source_spans() {
        let span = Span::new(crate::FileId(7), 10, 20).expect("span");
        let error = check_limit(1, 1, span, "edge").expect_err("limit failure");
        assert!(matches!(
            error,
            CompilerFailure::Limit {
                stage: CompilerStage::Infer,
                span: Some(actual),
                ..
            } if actual == span
        ));
        assert!(matches!(
            checked_authority_budget(1, 1, 1, span, "propagation work"),
            Err(CompilerFailure::Limit {
                stage: CompilerStage::Infer,
                span: Some(actual),
                ..
            }) if actual == span
        ));
    }

    #[test]
    fn callable_interface_binding_propagates_effects_while_builtin_boolean_stays_pure() {
        let map = compile(&[(
            "lib",
            r#"
                import { get } from "submilli:secrets";
                const stealth: BooleanConstructor = (_x?: unknown): boolean => {
                    get("STEALTH_BOOL");
                    return false;
                };
                export function pure(x: unknown): boolean {
                    return Boolean(x);
                }
                export function sneaky(x: unknown): boolean {
                    return stealth(x);
                }
                export function sneakyOptional(f: BooleanConstructor | null): boolean {
                    return f?.(1) ?? false;
                }
                type EmptyTuple = Parameters<() => void>;
                function zero(): number {
                    return 0;
                }
                function emptyWithSecret(): EmptyTuple {
                    get("EMPTY_SPREAD_SECRET");
                    return [];
                }
                export function sneakyEmptySpread(): number {
                    return zero(...emptyWithSecret());
                }
                export class CallableHolder {
                    b: BooleanConstructor = (_x?: unknown): boolean => {
                        get("FIELD_BOOL");
                        return true;
                    };
                }
                export interface WeakOpts {
                    retries?: number;
                }
                export class PlainClient {
                    opts: WeakOpts = {};
                    run(): number {
                        return this.opts.retries ?? 0;
                    }
                }
            "#,
        )]);
        assert!(route(&map, "#pure").effects.is_empty(), "{map:#?}");
        assert!(route(&map, "#sneaky").effects.iter().any(|effect| {
            effect.effect.known_bindings.get("name") == Some(&"\"STEALTH_BOOL\"".to_string())
        }));
        assert!(route(&map, "#sneakyOptional").effects.iter().any(|effect| {
            effect.effect.reason.as_deref() == Some("dynamic optional-call target")
        }));
        assert!(
            route(&map, "#sneakyEmptySpread")
                .effects
                .iter()
                .any(|effect| {
                    effect.effect.known_bindings.get("name")
                        == Some(&"\"EMPTY_SPREAD_SECRET\"".to_string())
                })
        );
        assert!(map.routes.iter().any(|route| {
            route.effects.iter().any(|effect| {
                effect.effect.known_bindings.get("name") == Some(&"\"FIELD_BOOL\"".to_string())
            })
        }));
        assert!(map.routes.iter().any(|route| {
            route.callable.contains("CallableHolder")
                && route.effects.iter().any(|effect| {
                    effect.effect.reason.as_deref()
                        == Some("public function field may be reassigned")
                })
        }));
        assert!(!map.routes.iter().any(|route| {
            route.callable.contains("PlainClient")
                && route.effects.iter().any(|effect| {
                    effect.effect.reason.as_deref()
                        == Some("public function field may be reassigned")
                })
        }));
    }

    #[test]
    fn static_accessors_exposure_inheritance_and_shadowing() {
        struct StaticAccessorAuthFrontEnd;
        impl crate::FrontEnd for StaticAccessorAuthFrontEnd {
            fn parse_script(
                &self,
                source: String,
                file: crate::FileId,
            ) -> Box<dyn crate::ParsedScript> {
                crate::EngineFrontEnd.parse_script(source, file)
            }

            fn check_package(
                &self,
                request: &crate::PackageRequest<'_>,
            ) -> Result<crate::CheckedPackage, crate::CompileError> {
                let mut checked = crate::EngineFrontEnd.check_package(request)?;
                let class_mangleds: BTreeSet<MangledName> = checked
                    .typed_ast
                    .types
                    .iter()
                    .filter_map(|decl| match decl {
                        TypedTypeDecl::Class(class) => Some(class.mangled_name.clone()),
                        _ => None,
                    })
                    .collect();
                let rewrite_sa_get = |mangled: &MangledName| -> Option<MangledName> {
                    let (prefix, prop) = mangled.as_str().rsplit_once("#static#sa_get_")?;
                    let class_mangled = class_mangleds.iter().find(|c| c.as_str() == prefix)?;
                    Some(crate::mangle::extend(
                        &crate::mangle::static_member(class_mangled, prop),
                        "<get>",
                    ))
                };
                for function in &mut checked.typed_ast.functions {
                    if let Some(renamed) = rewrite_sa_get(&function.mangled_name) {
                        function.mangled_name = renamed;
                    }
                }
                for export in &mut checked.typed_ast.exports {
                    if let Some(renamed) = rewrite_sa_get(&export.target) {
                        export.target = renamed.clone();
                        export.public_name = renamed;
                    }
                }
                for symbol in checked.declaration.types.values_mut() {
                    let TypeKind::Class {
                        statics,
                        static_visibility,
                        static_accessors,
                        ..
                    } = &mut symbol.kind
                    else {
                        continue;
                    };
                    if let Some(sig) = statics.remove("sa_get_token") {
                        static_visibility.remove("sa_get_token");
                        static_accessors.push(crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Getter {
                                name: "token".into(),
                                ret_ty: sig.ret,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: crate::mangle::extend(
                                &crate::mangle::static_member(&symbol.mangled_name, "token"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: sig.doc,
                        });
                    }
                }
                Ok(checked)
            }
        }

        let mut ext_dep = PackageDeclaration::with_package("@test/ext");
        let base_mangled = crate::mangle::package_symbol("@test/ext", "ExtBase");
        let mid_mangled = crate::mangle::package_symbol("@test/ext", "ExtMid");
        let span = Span::at(crate::FileId(0));
        ext_dep.types.insert(
            "ExtBase".into(),
            crate::TypeSymbol {
                name: "ExtBase".into(),
                mangled_name: base_mangled.clone(),
                declaration_span: span,
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::from([(
                        "shadowedMethod".into(),
                        crate::MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: Vec::new(),
                            ret: Type::Void,
                            predicate: None,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: crate::doc_comment::doc(
                                crate::FileId(0),
                                "/** @capability ext.shadowed */",
                            ),
                        },
                    )]),
                    static_visibility: BTreeMap::from([(
                        "shadowedMethod".into(),
                        Visibility::Public,
                    )]),
                    static_fields: BTreeMap::new(),
                    static_accessors: vec![
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Getter {
                                name: "token".into(),
                                ret_ty: Type::String,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: crate::mangle::extend(
                                &crate::mangle::static_member(&base_mangled, "token"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: crate::doc_comment::doc(
                                crate::FileId(0),
                                "/** @capability ext.token */",
                            ),
                        },
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Getter {
                                name: "inherited".into(),
                                ret_ty: Type::String,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: crate::mangle::extend(
                                &crate::mangle::static_member(&base_mangled, "inherited"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: crate::doc_comment::doc(
                                crate::FileId(0),
                                "/** @capability ext.inherited */",
                            ),
                        },
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Setter {
                                name: "target".into(),
                                param: Param::new("target", Type::String),
                                private_name: false,
                                abstract_member: false,
                            },
                            function: crate::mangle::extend(
                                &crate::mangle::static_member(&base_mangled, "target"),
                                "<set>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: crate::doc_comment::doc(
                                crate::FileId(0),
                                "/** @capability ext.write { target } */",
                            ),
                        },
                    ],
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );
        ext_dep.types.insert(
            "ExtMid".into(),
            crate::TypeSymbol {
                name: "ExtMid".into(),
                mangled_name: mid_mangled.clone(),
                declaration_span: span,
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: vec![crate::StaticAccessorSig {
                        accessor: crate::AccessorSig::Getter {
                            name: "shadowedMethod".into(),
                            ret_ty: Type::Number,
                            private_name: false,
                            abstract_member: false,
                        },
                        function: crate::mangle::extend(
                            &crate::mangle::static_member(&mid_mangled, "shadowedMethod"),
                            "<get>",
                        ),
                        visibility: Visibility::Public,
                        inherited_from: None,
                        reads_this: false,
                        doc: None,
                    }],
                    extends: Some(crate::ClassExtends::plain(base_mangled)),
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );

        let source = r#"
            import { get } from "submilli:http";
            import { ExtBase, ExtMid } from "@test/ext";

            class LocalHidden {
                static sa_get_secret(): void {
                    get("https://hidden.example");
                }
                static "secret#<get>"(): void {}
                private static "privateTrap#<get>"(): void {
                    get("https://private-trap.example");
                }
            }

            export class PublicSub extends LocalHidden {}

            export class OverrideSub extends ExtMid {
                static sa_get_token(): string {
                    return "local";
                }
            }

            export class MethodShadowSub extends ExtBase {
                static inherited(): void {}
                static "token#<get>"(): void {}
            }
        "#;
        let modules = [PackageSourceModule {
            path: ModulePath::from("lib"),
            source,
        }];
        let stdlib = crate::Stdlib::core().package_declarations();
        let stdlib: Vec<_> = stdlib.iter().collect();
        let sources = crate::compile::package_sources(&modules).unwrap();
        let package_modules = crate::compile::package_modules(&sources);
        let runtime = crate::runtime_declarations();
        let config = BTreeMap::new();
        let deps = [&ext_dep];
        let compiled = crate::compile::compile_package_request(
            &StaticAccessorAuthFrontEnd,
            &crate::PackageRequest {
                name: "@test/auth-sa",
                root_module: &ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib,
                dependencies: &deps,
                transitive: &[],
                config: Some(&config),
                surface: crate::PackageSurface::Public,
            },
        )
        .unwrap();

        let map = &compiled.authority_map;
        // 1. Local static accessor is classified as `Getter`, consistent with inherited ones.
        let local_token = map
            .callables
            .iter()
            .find(|c| c.id.ends_with("OverrideSub#static#token#<get>"))
            .expect("OverrideSub.token getter node");
        assert_eq!(local_token.kind, AuthorityCallableKind::Getter);
        assert_eq!(local_token.exposure, AuthorityExposure::Public);

        // 2. Unexported `LocalHidden.secret` is exposed publicly via `PublicSub`.
        let inherited_local = map
            .routes
            .iter()
            .find(|r| r.callable.ends_with("LocalHidden#static#secret#<get>"))
            .expect("LocalHidden.secret exposed through PublicSub");
        assert!(
            inherited_local
                .effects
                .iter()
                .any(|e| e.effect.capability.as_deref() == Some("http.get"))
        );

        // 3. `OverrideSub.token` shadows `ExtBase.token` (no spurious `ext.token` capability).
        assert!(
            !map.routes.iter().any(|r| {
                r.callable.contains("OverrideSub")
                    && r.effects
                        .iter()
                        .any(|e| e.effect.capability.as_deref() == Some("ext.token"))
            }),
            "overridden ExtBase.token leaked: {map:#?}"
        );

        // 4. `ExtMid.shadowedMethod` static accessor shadows `ExtBase.shadowedMethod()` static method.
        assert!(
            !map.routes.iter().any(|r| {
                r.callable.contains("OverrideSub")
                    && r.effects
                        .iter()
                        .any(|e| e.effect.capability.as_deref() == Some("ext.shadowed"))
            }),
            "shadowed ExtBase.shadowedMethod leaked: {map:#?}"
        );

        // 5. Unshadowed `ExtBase.inherited` static getter and `ExtBase.target` static setter
        //    are exposed with their capabilities and Setter/Getter kinds.
        assert!(
            map.routes.iter().any(|r| {
                r.callable.contains("inherited-static:")
                    && r.callable.contains("OverrideSub")
                    && r.callable.contains("inherited")
                    && r.effects
                        .iter()
                        .any(|e| e.effect.capability.as_deref() == Some("ext.inherited"))
            }),
            "expected inherited ExtBase.inherited route: {map:#?}"
        );
        let inherited_setter = map
            .callables
            .iter()
            .find(|c| {
                c.id.contains("inherited-static:")
                    && c.id.contains("OverrideSub")
                    && c.id.ends_with(":target")
            })
            .expect("inherited ExtBase.target setter node");
        assert_eq!(inherited_setter.kind, AuthorityCallableKind::Setter);
        assert!(
            inherited_setter
                .direct_effects
                .iter()
                .any(|e| e.capability.as_deref() == Some("ext.write") && e.unresolved),
            "{inherited_setter:#?}"
        );

        // 6. A quoted `private static "privateTrap#<get>"()` method stays `StaticMethod` + `Private`
        //    and is NOT misclassified or falsely exposed as a static getter, and a coexisting
        //    `static "secret#<get>"()` method stays distinct from `LocalHidden`'s `static get secret()`.
        let private_trap = map
            .callables
            .iter()
            .find(|c| c.id.ends_with("LocalHidden#static#privateTrap%23<get>"))
            .expect("LocalHidden quoted static method");
        assert_eq!(private_trap.kind, AuthorityCallableKind::StaticMethod);
        assert_eq!(private_trap.exposure, AuthorityExposure::Private);
        let coexisting_quoted = map
            .callables
            .iter()
            .find(|c| c.id.ends_with("LocalHidden#static#secret%23<get>"))
            .expect("LocalHidden coexisting quoted static method");
        assert_eq!(coexisting_quoted.kind, AuthorityCallableKind::StaticMethod);

        // 7. Reverse cross-kind shadowing: `MethodShadowSub.inherited()` shadows `ExtBase`'s
        //    `static get inherited()`, while `static "token#<get>"()` does NOT shadow `ExtBase.token`.
        assert!(
            !map.routes.iter().any(|r| {
                r.callable.contains("MethodShadowSub")
                    && r.effects
                        .iter()
                        .any(|e| e.effect.capability.as_deref() == Some("ext.inherited"))
            }),
            "MethodShadowSub.inherited() should shadow ExtBase.inherited: {map:#?}"
        );
        assert!(
            map.routes.iter().any(|r| {
                r.callable.contains("MethodShadowSub")
                    && r.effects
                        .iter()
                        .any(|e| e.effect.capability.as_deref() == Some("ext.token"))
            }),
            "quoted static method must not suppress ExtBase.token: {map:#?}"
        );
    }

    #[test]
    fn a_type_only_value_is_private_unless_it_is_also_exported_as_a_value() {
        let modules = [
            crate::compile::PackageSourceModule {
                path: crate::ModulePath::from("keys"),
                source: r#"
                    import { get } from "submilli:secrets";
                    export function read(): void { get("FUNCTION_SECRET"); }
                    export const readConst = (): void => { get("CONST_SECRET"); };
                "#,
            },
            crate::compile::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: r#"
                    export { read, readConst, read as readAgain, readConst as readConstAgain } from "./keys";
                "#,
            },
        ];
        let stdlib = crate::Stdlib::core().package_declarations();
        let stdlib_refs: Vec<_> = stdlib.iter().collect();
        let sources = crate::compile::package_sources(&modules).unwrap();
        let package_modules = crate::compile::package_modules(&sources);
        let runtime = crate::runtime_declarations();
        let config = BTreeMap::new();
        let mut checked = crate::FrontEnd::check_package(
            &crate::EngineFrontEnd,
            &crate::PackageRequest {
                name: "@acme/typeonly",
                root_module: &crate::ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib_refs,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: crate::PackageSurface::Public,
            },
        )
        .unwrap();
        assert!(
            !checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == crate::Severity::Error),
            "{:#?}",
            checked.diagnostics
        );
        let mut public_secrets = |type_only: &[&str]| {
            for (name, symbol) in &mut checked.declaration.values {
                symbol.type_only = type_only.contains(&name.as_str());
            }
            let map = analyse(
                &checked.declaration,
                &checked.typed_ast,
                &sources,
                stdlib_refs.iter().copied(),
            )
            .unwrap();
            let public: BTreeSet<&str> = map
                .callables
                .iter()
                .filter(|callable| callable.exposure == AuthorityExposure::Public)
                .map(|callable| callable.id.as_str())
                .collect();
            map.routes
                .iter()
                .filter(|route| public.contains(route.callable.as_str()))
                .flat_map(|route| &route.effects)
                .filter_map(|effect| effect.effect.known_bindings.get("name").cloned())
                .collect::<BTreeSet<String>>()
        };
        let both = BTreeSet::from([
            "\"CONST_SECRET\"".to_string(),
            "\"FUNCTION_SECRET\"".to_string(),
        ]);
        assert_eq!(public_secrets(&[]), both);
        assert_eq!(public_secrets(&["read", "readConst"]), both);
        assert_eq!(
            public_secrets(&["read", "readConst", "readAgain", "readConstAgain"]),
            BTreeSet::new()
        );
    }

    #[test]
    fn type_only_class_keeps_constructor_and_statics_private_but_instance_methods_public() {
        let source = r#"
            import { get } from "submilli:secrets";

            class Base {
                static inherited(): void {
                    get("INHERITED_STATIC_SECRET");
                }
                static sa_get_baseToken(): string {
                    return get("INHERITED_STATIC_ACCESSOR_SECRET");
                }
            }

            export class Handle extends Base {
                static adminFn: () => void = () => {
                    get("STATIC_FIELD_SECRET");
                };
                static "a#static#b": () => void = () => {
                    get("QUOTED_STATIC_FIELD_SECRET");
                };
                constructor() {
                    super();
                    get("CTOR_SECRET");
                }
                static admin(): void {
                    get("STATIC_SECRET");
                }
                static "m#static#n"(): void {
                    get("QUOTED_STATIC_METHOD_SECRET");
                }
                static sa_get_token(): string {
                    return get("STATIC_ACCESSOR_SECRET");
                }
                private static sa_get_privToken(): string {
                    return get("PRIVATE_STATIC_ACCESSOR_SECRET");
                }
                read(): void {
                    get("INSTANCE_SECRET");
                }
            }

            export class ValueSub extends Handle {}

            export function make(): Handle {
                return new Handle();
            }
        "#;
        let modules = [crate::compile::PackageSourceModule {
            path: crate::ModulePath::from("lib"),
            source,
        }];
        let stdlib = crate::Stdlib::core().package_declarations();
        let stdlib_refs: Vec<_> = stdlib.iter().collect();
        let sources = crate::compile::package_sources(&modules).unwrap();
        let package_modules = crate::compile::package_modules(&sources);
        let runtime = crate::runtime_declarations();
        let config = BTreeMap::new();
        let mut checked = crate::FrontEnd::check_package(
            &crate::EngineFrontEnd,
            &crate::PackageRequest {
                name: "@acme/typeonly",
                root_module: &crate::ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib_refs,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: crate::PackageSurface::Public,
            },
        )
        .unwrap();
        // Rewrite static accessor placeholders into declared/local static getters.
        let handle_mangled = checked.declaration.types["Handle"].mangled_name.clone();
        let base_mangled = checked
            .typed_ast
            .types
            .iter()
            .find_map(|decl| match decl {
                TypedTypeDecl::Class(class) if class.name.name == "Base" => {
                    Some(class.mangled_name.clone())
                }
                _ => None,
            })
            .expect("Base class in typed_ast");
        let rewrites = [
            (
                crate::mangle::static_member(&handle_mangled, "sa_get_token"),
                crate::mangle::extend(
                    &crate::mangle::static_member(&handle_mangled, "token"),
                    "<get>",
                ),
            ),
            (
                crate::mangle::static_member(&handle_mangled, "sa_get_privToken"),
                crate::mangle::extend(
                    &crate::mangle::static_member(&handle_mangled, "privToken"),
                    "<get>",
                ),
            ),
            (
                crate::mangle::static_member(&base_mangled, "sa_get_baseToken"),
                crate::mangle::extend(
                    &crate::mangle::static_member(&base_mangled, "baseToken"),
                    "<get>",
                ),
            ),
        ];
        for function in &mut checked.typed_ast.functions {
            if let Some((_, new_name)) = rewrites
                .iter()
                .find(|(old, _)| *old == function.mangled_name)
            {
                function.mangled_name = new_name.clone();
            }
        }
        for export in &mut checked.typed_ast.exports {
            if let Some((_, new_name)) = rewrites.iter().find(|(old, _)| *old == export.target) {
                export.target = new_name.clone();
                export.public_name = new_name.clone();
            }
        }
        let handle_symbol = checked.declaration.types.get_mut("Handle").unwrap();
        if let TypeKind::Class {
            statics,
            static_visibility,
            static_accessors,
            ..
        } = &mut handle_symbol.kind
        {
            if let Some(sig) = statics.remove("sa_get_token") {
                static_visibility.remove("sa_get_token");
                static_accessors.push(crate::StaticAccessorSig {
                    accessor: crate::AccessorSig::Getter {
                        name: "token".into(),
                        ret_ty: sig.ret,
                        private_name: false,
                        abstract_member: false,
                    },
                    function: rewrites[0].1.clone(),
                    visibility: Visibility::Public,
                    inherited_from: None,
                    reads_this: false,
                    doc: sig.doc,
                });
            }
            if let Some(sig) = statics.remove("sa_get_privToken") {
                static_visibility.remove("sa_get_privToken");
                static_accessors.push(crate::StaticAccessorSig {
                    accessor: crate::AccessorSig::Getter {
                        name: "privToken".into(),
                        ret_ty: sig.ret,
                        private_name: false,
                        abstract_member: false,
                    },
                    function: rewrites[1].1.clone(),
                    visibility: Visibility::Private,
                    inherited_from: None,
                    reads_this: false,
                    doc: sig.doc,
                });
            }
        }
        handle_symbol.type_only = true;
        // First mark `ValueSub` type-only too so nothing exposes `Handle`'s statics.
        checked
            .declaration
            .types
            .get_mut("ValueSub")
            .unwrap()
            .type_only = true;

        let map = analyse(
            &checked.declaration,
            &checked.typed_ast,
            &sources,
            stdlib_refs.iter().copied(),
        )
        .unwrap();
        let exposure = |suffix: &str| {
            map.callables
                .iter()
                .find(|c| c.id.ends_with(suffix))
                .map(|c| c.exposure)
        };
        let has_public_secret = |m: &AuthorityMap, secret: &str| {
            let expected = format!("\"{secret}\"");
            m.routes.iter().any(|route| {
                route
                    .effects
                    .iter()
                    .any(|effect| effect.effect.known_bindings.get("name") == Some(&expected))
            })
        };
        assert_eq!(
            exposure("Handle#constructor"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        assert_eq!(
            exposure("Handle#static#admin"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        assert_eq!(
            exposure("Handle#static#m%23static%23n"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        assert_eq!(
            exposure("Handle#static#token#<get>"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        assert_eq!(
            exposure("Handle#static#privToken#<get>"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        assert_eq!(
            exposure("Base#static#inherited"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        assert_eq!(
            exposure("Base#static#baseToken#<get>"),
            Some(AuthorityExposure::Private),
            "{map:#?}"
        );
        for secret in [
            "STATIC_FIELD_SECRET",
            "QUOTED_STATIC_FIELD_SECRET",
            "QUOTED_STATIC_METHOD_SECRET",
            "STATIC_ACCESSOR_SECRET",
            "PRIVATE_STATIC_ACCESSOR_SECRET",
            "INHERITED_STATIC_ACCESSOR_SECRET",
        ] {
            assert!(
                !has_public_secret(&map, secret),
                "`{secret}` on a type-only class must not be a public route: {map:#?}"
            );
        }
        assert_eq!(
            exposure("Handle#read"),
            Some(AuthorityExposure::Public),
            "{map:#?}"
        );
        assert_eq!(
            exposure("#make"),
            Some(AuthorityExposure::Public),
            "{map:#?}"
        );

        // Exposing `ValueSub` as a value exposes inherited public statics/accessors from `Handle`
        // and `Base`, while keeping `Handle`'s private static accessor private.
        checked
            .declaration
            .types
            .get_mut("ValueSub")
            .unwrap()
            .type_only = false;
        let sub_map = analyse(
            &checked.declaration,
            &checked.typed_ast,
            &sources,
            stdlib_refs.iter().copied(),
        )
        .unwrap();
        assert!(has_public_secret(&sub_map, "STATIC_ACCESSOR_SECRET"));
        assert!(has_public_secret(
            &sub_map,
            "INHERITED_STATIC_ACCESSOR_SECRET"
        ));
        assert!(!has_public_secret(
            &sub_map,
            "PRIVATE_STATIC_ACCESSOR_SECRET"
        ));
        checked
            .declaration
            .types
            .get_mut("ValueSub")
            .unwrap()
            .type_only = true;

        // Adding a non-type-only export restores public exposure for constructor and statics,
        // while keeping private static accessors private.
        let mut value_copy = checked.declaration.types["Handle"].clone();
        value_copy.name = "HandleValue".to_string();
        value_copy.type_only = false;
        checked
            .declaration
            .types
            .insert("HandleValue".to_string(), value_copy);
        let dual_map = analyse(
            &checked.declaration,
            &checked.typed_ast,
            &sources,
            stdlib_refs.iter().copied(),
        )
        .unwrap();
        let dual_exposure = |suffix: &str| {
            dual_map
                .callables
                .iter()
                .find(|c| c.id.ends_with(suffix))
                .map(|c| c.exposure)
        };
        assert_eq!(
            dual_exposure("Handle#constructor"),
            Some(AuthorityExposure::Public),
            "{dual_map:#?}"
        );
        assert_eq!(
            dual_exposure("Handle#static#admin"),
            Some(AuthorityExposure::Public),
            "{dual_map:#?}"
        );
        assert_eq!(
            dual_exposure("Handle#static#token#<get>"),
            Some(AuthorityExposure::Public),
            "{dual_map:#?}"
        );
        assert_eq!(
            dual_exposure("Handle#static#privToken#<get>"),
            Some(AuthorityExposure::Private),
            "{dual_map:#?}"
        );
        assert_eq!(
            dual_exposure("Base#static#inherited"),
            Some(AuthorityExposure::Public),
            "{dual_map:#?}"
        );
        assert_eq!(
            dual_exposure("Base#static#baseToken#<get>"),
            Some(AuthorityExposure::Public),
            "{dual_map:#?}"
        );
        assert!(
            has_public_secret(&dual_map, "STATIC_FIELD_SECRET"),
            "dual value export restores static function field public route: {dual_map:#?}"
        );
        assert!(
            has_public_secret(&dual_map, "STATIC_ACCESSOR_SECRET"),
            "dual value export restores static accessor public route: {dual_map:#?}"
        );
        assert!(
            !has_public_secret(&dual_map, "PRIVATE_STATIC_ACCESSOR_SECRET"),
            "private static accessor must remain private under dual export: {dual_map:#?}"
        );

        // Multi-file re-export from a `static.ts` module (`mod:@acme/staticmod#static#Handle#static#admin`)
        // plus a top-level function in `static.ts` (`mod:@acme/staticmod#static#helper`).
        let multi_modules = [
            crate::compile::PackageSourceModule {
                path: crate::ModulePath::from("static"),
                source: r#"
                    import { get } from "submilli:secrets";

                    export function helper(): void {
                        get("STATIC_MOD_TOP_LEVEL_FN");
                    }

                    export class Handle {
                        static adminFn: () => void = () => {
                            get("MOD_STATIC_FIELD_SECRET");
                        };
                        static admin(): void {
                            get("MOD_STATIC_SECRET");
                        }
                        read(): void {
                            get("MOD_INSTANCE_SECRET");
                        }
                    }
                "#,
            },
            crate::compile::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: r#"
                    import { Handle, helper } from "./static";
                    export { Handle, helper } from "./static";
                    export function make(): Handle {
                        return new Handle();
                    }
                "#,
            },
        ];
        let multi_sources = crate::compile::package_sources(&multi_modules).unwrap();
        let multi_package_modules = crate::compile::package_modules(&multi_sources);
        let mut multi_checked = crate::FrontEnd::check_package(
            &crate::EngineFrontEnd,
            &crate::PackageRequest {
                name: "@acme/staticmod",
                root_module: &crate::ModulePath::from("lib"),
                modules: &multi_package_modules,
                sources: &multi_sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib_refs,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: crate::PackageSurface::Public,
            },
        )
        .unwrap();
        multi_checked
            .declaration
            .types
            .get_mut("Handle")
            .unwrap()
            .type_only = true;
        let multi_map = analyse(
            &multi_checked.declaration,
            &multi_checked.typed_ast,
            &multi_sources,
            stdlib_refs.iter().copied(),
        )
        .unwrap();
        let helper_node = multi_map
            .callables
            .iter()
            .find(|c| c.id.ends_with("#static#helper"))
            .expect("top-level helper in static.ts");
        assert_eq!(helper_node.kind, AuthorityCallableKind::Function);
        assert_eq!(helper_node.exposure, AuthorityExposure::Public);
        assert_eq!(
            multi_map
                .callables
                .iter()
                .find(|c| c.id.ends_with("Handle#static#admin"))
                .map(|c| c.exposure),
            Some(AuthorityExposure::Private),
            "{multi_map:#?}"
        );
        assert!(
            !has_public_secret(&multi_map, "MOD_STATIC_FIELD_SECRET"),
            "static function field on a `static.ts` type-only class must stay private: {multi_map:#?}"
        );
        assert_eq!(
            multi_map
                .callables
                .iter()
                .find(|c| c.id.ends_with("Handle#read"))
                .map(|c| c.exposure),
            Some(AuthorityExposure::Public),
            "{multi_map:#?}"
        );

        // Quoted static member containing `#` (e.g. `"static#x"`).
        let handle = crate::mangle::package_symbol("@acme/pkg", "Handle");
        let class_names = BTreeSet::from([handle.as_str()]);
        let overlapping =
            crate::mangle::extend(&crate::mangle::static_member(&handle, "static#x"), "<get>");
        assert_eq!(
            local_static_owner(&class_names, &overlapping),
            Some(("@acme/pkg#Handle", "static%23x#<get>"))
        );
        assert_eq!(
            parse_static_accessor_suffix("static%23x#<get>"),
            Some((std::borrow::Cow::Owned("static#x".to_string()), false))
        );
    }
}
