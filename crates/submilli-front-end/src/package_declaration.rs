//! Top-level declarations of a module, indexed by symbol space.
//!
//! `PackageDeclaration` is to a Submilli module what a `.d.ts` file is to a TypeScript
//! module — a description of what the module exposes to the outside world.
//! Codegen consumes its own module's declaration as well as the declarations of
//! every imported module to translate symbolic names into Wasm import entries
//! and (post-MVP) to look up signatures for cross-module calls.

use std::collections::{BTreeMap, BTreeSet};

use crate::{Shape, Span, Type, TypedAst};
use serde::{Deserialize, Serialize};

/// The host fn a virtual package's functions dispatch through, in place of
/// per-function Wasm imports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualDispatch {
    /// `@mcp/<server>`: `submilli:mcp.call(server, tool, argsJson)`.
    Mcp { server: String },
    /// `@tools`, the session's application tools: `submilli:tools.call(tool, argsJson)`.
    Tools,
}

impl VirtualDispatch {
    /// The source-level package name.
    pub fn package_name(&self) -> String {
        match self {
            VirtualDispatch::Mcp { server } => format!("@mcp/{server}"),
            VirtualDispatch::Tools => crate::mangle::TOOLS_PACKAGE.to_string(),
        }
    }

    /// The internal host module whose `call` every function dispatches through.
    pub fn host_module(&self) -> &'static str {
        match self {
            VirtualDispatch::Mcp { .. } => crate::mangle::MCP_MODULE_NAME,
            VirtualDispatch::Tools => crate::mangle::TOOLS_MODULE_NAME,
        }
    }
}

/// Maps are `BTreeMap` for deterministic iteration order; codegen derives stable function-index assignments from it.
///
/// Directly constructed declarations must pass [`Self::check_type_limits`] before
/// cloning, formatting, serializing, or calling type/shape accessors. Checked
/// compilation validates borrowed declarations before any such consumer. Mutation
/// invalidates that validation; namespace destruction itself needs no validation.
#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PackageDeclaration {
    /// Physical user-code signatures, separate from the source API. Inferred
    /// refinements may not describe the values crossing a runtime boundary.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_functions: BTreeMap<crate::MangledName, RuntimeFunction>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_globals: BTreeMap<crate::MangledName, Type>,
    /// The package this declaration describes. Own symbols import from this
    /// module name; re-exported symbols of another package carry that declaring
    /// package's mangled name (`@t/base#C`, `@t/base#double`) and codegen
    /// imports them from the package named by their mangled name.
    pub package_name: String,
    /// `Some` for a virtual package (`@mcp/<server>` or `@tools`). Its functions
    /// resolve to `TypedExprKind::VirtualCall` and dispatch through one host fn
    /// for the whole package, so codegen skips emitting per-function imports for
    /// these. Set by the catalog mapper: the structured signal that replaces
    /// matching on the package name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_dispatch: Option<VirtualDispatch>,
    /// Exported functions and variables. A re-export of another package's value
    /// keeps that declaring package's mangled name and gets no `ExportEntry` on
    /// the re-exporting package's `TypedAst`.
    pub values: BTreeMap<String, ValueSymbol>,
    /// Named declarations (classes, interfaces, enums, aliases). Anonymous
    /// structural shapes live on `shapes`. A re-export of another package's
    /// type or class keeps that declaring package's mangled name.
    pub types: BTreeMap<String, TypeSymbol>,
    /// Compiler-only declarations used to reconstruct hidden runtime classes.
    /// These names never enter source imports or rendered package declarations.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_types: BTreeMap<String, TypeSymbol>,
    /// Generic functions using the hidden runtime-descriptor argument.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub runtime_generics: BTreeSet<crate::MangledName>,
    /// Anonymous structural shapes (`Object`, `Array`, `Union`) for cross-module WasmGC subtype alignment.
    pub shapes: Vec<crate::Shape>,
    /// Prelude-declared namespaces (`Math`, `Temporal`). User `namespace {}` is a parse error; always empty for user-source modules.
    pub namespaces: BTreeMap<String, NamespaceSymbol>,
    /// Functions and static methods whose closure cache the package exports as
    /// a global (see [`crate::mangle::closure_cache`]), so that a consumer reading
    /// one as a value gets the same closure the package itself does.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub closure_caches: BTreeSet<crate::MangledName>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeFunction {
    pub params: Vec<Type>,
    pub ret: Type,
    /// Whether the compiled implementation's trailing parameter is a rest
    /// parameter. Used when lowering an overloaded declaration whose
    /// implementation arity differs from the overloads' maximum arity.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_rest: bool,
    /// Number of runtime generic type parameters the compiled implementation
    /// expects in its trailing `$types` array. Used when lowering an overloaded
    /// declaration whose implementation declares more type parameters than its
    /// public overloads.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generic_count: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl PackageDeclaration {
    /// Prefer [`Self::with_package`] when the package name is known.
    pub fn new() -> Self {
        Self::with_package(crate::mangle::USER_PACKAGE)
    }

    pub fn with_package(package_name: impl Into<String>) -> Self {
        Self {
            package_name: package_name.into(),
            ..Self::default()
        }
    }

    /// The source import surface for consumers outside this package. The engine
    /// invokes the reserved lifecycle entry point through the full declaration.
    #[doc(hidden)]
    pub fn without_finalizer(mut self) -> Self {
        self.values.remove("finalizer");
        self
    }

    /// The function or variable exported as `name`, unless it is exported as a
    /// type alone, which leaves nothing to call or read.
    #[doc(hidden)]
    pub fn exported_value(&self, name: &str) -> Option<&ValueSymbol> {
        self.values.get(name).filter(|symbol| !symbol.type_only)
    }

    /// First-occurrence wins on duplicate names — typecheck has already emitted the diagnostic.
    pub fn from_typed_ast(ast: &TypedAst) -> Self {
        let mut defs = PackageDeclaration::with_package(ast.package_name.clone());
        for f in &ast.functions {
            if !f.generics.is_empty() {
                defs.runtime_generics.insert(f.mangled_name.clone());
            }
            defs.values
                .entry(f.name.name.clone())
                .or_insert_with(|| ValueSymbol {
                    name: f.name.name.clone(),
                    mangled_name: f.mangled_name.clone(),
                    declaration_span: f.name.span,
                    kind: ValueKind::Function {
                        overloads: Vec::new(),
                        generics: f.generics.clone(),
                        params: f.params.iter().map(param_from_typed).collect(),
                        ret: f.return_type.clone(),
                        type_predicate: f.type_predicate.clone(),
                        doc: f.doc.clone(),
                    },
                    type_only: false,
                });
        }
        for g in &ast.globals {
            defs.values
                .entry(g.name.name.clone())
                .or_insert_with(|| ValueSymbol {
                    name: g.name.name.clone(),
                    mangled_name: g.mangled_name.clone(),
                    declaration_span: g.name.span,
                    kind: match g.kind {
                        crate::GlobalKind::Let => ValueKind::Let {
                            ty: g.ty.clone(),
                            doc: g.doc.clone(),
                        },
                        crate::GlobalKind::Const => ValueKind::Const {
                            ty: g.ty.clone(),
                            doc: g.doc.clone(),
                        },
                    },
                    type_only: false,
                });
        }
        // Only aliases here; interfaces and enums are consumed from ast.types directly.
        for ty_decl in &ast.types {
            if let crate::TypedTypeDecl::Alias(alias) = ty_decl {
                defs.types
                    .entry(alias.name.name.clone())
                    .or_insert_with(|| TypeSymbol {
                        name: alias.name.name.clone(),
                        mangled_name: crate::mangle::package_symbol(
                            &ast.package_name,
                            &alias.name.name,
                        ),
                        declaration_span: alias.name.span,
                        kind: TypeKind::Alias {
                            generics: alias.generics.clone(),
                            ty: alias.ty.clone(),
                            doc: alias.doc.clone(),
                        },
                        type_only: false,
                    });
            }
        }
        defs.refresh_shapes();
        defs
    }

    /// The named type declared under `mangled`. `runtime_types` holds the
    /// declarations of every module under the name a type refers to them by;
    /// a type re-exported from the root module is also known by its public
    /// name, which only `types` records.
    pub fn type_symbol(&self, mangled: &crate::MangledName) -> Option<&TypeSymbol> {
        self.runtime_types
            .get(mangled.as_str())
            .or_else(|| symbol_named(self.types.values(), mangled))
            .or_else(|| {
                self.namespaces
                    .values()
                    .find_map(|namespace| namespace_type_symbol(namespace, mangled))
            })
    }

    /// The `Dispatch::Static` interface `ty` names in this package, if any.
    /// Direct calls on host constructor and namespace bindings (`Boolean`,
    /// `console`, `Temporal.Instant`) drop the binding receiver, whereas
    /// non-binding places of a satisfiable static interface (`const B:
    /// BooleanConstructor = fn`) hold live runtime values.
    pub fn static_interface_of(&self, ty: &Type) -> Option<&TypeSymbol> {
        let Type::InterfaceRef { mangled, .. } = ty.peel() else {
            return None;
        };
        self.type_symbol(mangled).filter(|symbol| {
            matches!(
                &symbol.kind,
                TypeKind::Interface {
                    dispatch: crate::Dispatch::Static,
                    ..
                }
            )
        })
    }

    /// Appends every value binding in this package whose declared type resolves
    /// to a `Dispatch::Static` interface in this package.
    pub fn collect_static_value_bindings(
        &self,
        out: &mut std::collections::BTreeSet<crate::MangledName>,
    ) {
        fn walk_values(
            values: &BTreeMap<String, ValueSymbol>,
            namespaces: &BTreeMap<String, NamespaceSymbol>,
            declaration: &PackageDeclaration,
            out: &mut std::collections::BTreeSet<crate::MangledName>,
        ) {
            for symbol in values.values() {
                let (ValueKind::Let { ty, .. } | ValueKind::Const { ty, .. }) = &symbol.kind else {
                    continue;
                };
                if declaration.static_interface_of(ty).is_some() {
                    out.insert(symbol.mangled_name.clone());
                }
            }
            for namespace in namespaces.values() {
                walk_values(&namespace.values, &namespace.namespaces, declaration, out);
            }
        }
        walk_values(&self.values, &self.namespaces, self, out);
    }

    pub fn refresh_shapes(&mut self) {
        self.shapes = self.collect_shapes();
    }

    pub fn collect_shapes(&self) -> Vec<Shape> {
        let mut collector = PackageShapeCollector::default();
        for value in self.values.values() {
            collector.collect_value(value);
        }
        for ty in self.types.values() {
            collector.collect_type_symbol(ty);
        }
        for namespace in self.namespaces.values() {
            collector.collect_namespace(namespace);
        }
        collector.shapes
    }

    /// Rejects oversized namespace metadata and types beyond the limits in
    /// [`crate::type_size`]. Declarations read from artifact JSON are bounded
    /// by the parser's nesting limit, but an embedder can build one directly,
    /// and every recursive walk over its types trusts those limits.
    pub fn check_type_limits(&self) -> Result<(), crate::type_size::TypeTooLarge> {
        check_namespace_limits(&self.namespaces)?;
        if self
            .runtime_functions
            .values()
            .any(|runtime| runtime.generic_count > crate::compiler_limits::MAX_FUNCTION_PARAMS)
        {
            return Err(crate::type_size::TypeTooLarge::Nodes);
        }
        let mut result = Ok(());
        self.for_each_type(&mut |ty| {
            if result.is_ok() {
                result = crate::type_size::check(ty);
            }
        });
        result
    }

    /// Calls `visit` on every type the declaration holds. Structures are
    /// destructured exhaustively so a new type-bearing field has to be added
    /// here, and nested namespaces are walked without recursion.
    fn for_each_type(&self, visit: &mut dyn FnMut(&Type)) {
        let Self {
            runtime_functions,
            runtime_globals,
            package_name: _,
            virtual_dispatch: _,
            values,
            types,
            runtime_types,
            runtime_generics: _,
            shapes,
            namespaces,
            closure_caches: _,
        } = self;
        for RuntimeFunction {
            params,
            ret,
            has_rest: _,
            generic_count: _,
        } in runtime_functions.values()
        {
            params.iter().for_each(&mut *visit);
            visit(ret);
        }
        runtime_globals.values().for_each(&mut *visit);
        values.values().for_each(|value| value_types(value, visit));
        types
            .values()
            .chain(runtime_types.values())
            .for_each(|symbol| type_symbol_types(symbol, visit));
        for shape in shapes {
            match shape {
                Shape::Object {
                    fields,
                    index,
                    more_indexes,
                } => {
                    fields.values().for_each(|field| visit(&field.ty));
                    index_signature_types(index, more_indexes, visit);
                }
                Shape::Array(element) => visit(element),
                Shape::Tuple(members) => {
                    members.iter().for_each(&mut *visit);
                }
                Shape::Union(members) => {
                    members.iter().for_each(&mut *visit);
                }
            }
        }
        let mut pending: Vec<&NamespaceSymbol> = namespaces.values().collect();
        while let Some(namespace) = pending.pop() {
            let NamespaceSymbol {
                name: _,
                mangled_prefix: _,
                declaration_span: _,
                values,
                types,
                namespaces,
                doc: _,
            } = namespace;
            values.values().for_each(|value| value_types(value, visit));
            types
                .values()
                .for_each(|symbol| type_symbol_types(symbol, visit));
            pending.extend(namespaces.values());
        }
    }
}

fn check_namespace_limits(
    namespaces: &BTreeMap<String, NamespaceSymbol>,
) -> Result<(), crate::type_size::TypeTooLarge> {
    use crate::compiler_limits::{
        MAX_NAMESPACE_DEPTH, MAX_NAMESPACE_NODES, MAX_NAMESPACE_PATH_BYTES,
    };
    use crate::type_size::TypeTooLarge;

    // Iterator frames bound the frontier by depth, not the width of public input.
    let mut pending = vec![(namespaces.iter(), 0usize)];
    let mut nodes: usize = 0;
    let mut path_bytes = 0usize;
    while let Some((siblings, prefix_bytes)) = pending.last_mut() {
        let Some((name, namespace)) = siblings.next() else {
            pending.pop();
            continue;
        };
        let path_len = prefix_bytes.saturating_add(name.len());
        nodes = nodes.saturating_add(1);
        path_bytes = path_bytes.saturating_add(path_len);
        for name in namespace.types.keys() {
            path_bytes =
                path_bytes.saturating_add(path_len.saturating_add(1).saturating_add(name.len()));
            if path_bytes > MAX_NAMESPACE_PATH_BYTES {
                return Err(TypeTooLarge::NamespaceMetadata);
            }
        }
        if nodes > MAX_NAMESPACE_NODES
            || pending.len() > MAX_NAMESPACE_DEPTH
            || path_bytes > MAX_NAMESPACE_PATH_BYTES
        {
            return Err(TypeTooLarge::NamespaceMetadata);
        }
        if !namespace.namespaces.is_empty() {
            pending.push((namespace.namespaces.iter(), path_len.saturating_add(1)));
        }
    }
    Ok(())
}

fn namespace_type_symbol<'a>(
    namespace: &'a NamespaceSymbol,
    mangled: &crate::MangledName,
) -> Option<&'a TypeSymbol> {
    symbol_named(namespace.types.values(), mangled).or_else(|| {
        namespace
            .namespaces
            .values()
            .find_map(|child| namespace_type_symbol(child, mangled))
    })
}

fn symbol_named<'a>(
    mut symbols: impl Iterator<Item = &'a TypeSymbol>,
    mangled: &crate::MangledName,
) -> Option<&'a TypeSymbol> {
    symbols.find(|symbol| symbol.mangled_name == *mangled)
}

fn value_types(value: &ValueSymbol, visit: &mut dyn FnMut(&Type)) {
    match &value.kind {
        ValueKind::Function {
            overloads,
            generics,
            params,
            ret,
            type_predicate,
            doc: _,
        } => {
            for signature in overloads {
                generic_types(&signature.generics, visit);
                signature.params.iter().for_each(|param| visit(&param.ty));
                visit(&signature.ret);
                if let Some(predicate) = &signature.predicate {
                    visit(&predicate.asserted_type);
                }
            }
            generic_types(generics, visit);
            params.iter().for_each(|param| visit(&param.ty));
            visit(ret);
            if let Some(predicate) = type_predicate {
                visit(&predicate.asserted_type);
            }
        }
        ValueKind::Let { ty, doc: _ } | ValueKind::Const { ty, doc: _ } => visit(ty),
    }
}

fn type_symbol_types(symbol: &TypeSymbol, visit: &mut dyn FnMut(&Type)) {
    match &symbol.kind {
        TypeKind::Interface { generics, .. }
        | TypeKind::Class { generics, .. }
        | TypeKind::Alias { generics, .. } => generic_types(generics, visit),
        _ => {}
    }
    match &symbol.kind {
        TypeKind::Interface {
            extends,
            generics: _,
            methods,
            call,
            construct,
            properties,
            index,
            more_indexes,
            dispatch: _,
            doc: _,
        } => {
            extends.iter().for_each(&mut *visit);
            methods
                .values()
                .chain(call)
                .chain(construct)
                .for_each(|method| method_types(method, visit));
            properties.values().for_each(|property| visit(&property.ty));
            index_signature_types(index, more_indexes, visit);
        }
        TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. } => {}
        TypeKind::Alias {
            generics: _,
            ty,
            doc: _,
        } => visit(ty),
        TypeKind::Class {
            abstract_class: _,
            generics: _,
            fields,
            narrowing_checks,
            methods,
            method_visibility: _,
            accessors,
            constructor,
            constructor_visibility: _,
            statics,
            static_visibility: _,
            static_fields,
            static_accessors,
            extends,
            implements: _,
            doc: _,
        } => {
            fields
                .values()
                .chain(static_fields.values())
                .for_each(|field| visit(&field.ty));
            for check in narrowing_checks.values() {
                narrowing_check_types(check, visit);
            }
            methods
                .values()
                .chain(statics.values())
                .for_each(|method| method_types(method, visit));
            for accessor in accessors
                .iter()
                .chain(static_accessors.iter().map(|entry| &entry.accessor))
            {
                match accessor {
                    AccessorSig::Getter {
                        name: _,
                        ret_ty,
                        private_name: _,
                        abstract_member: _,
                    } => visit(ret_ty),
                    AccessorSig::Setter {
                        name: _,
                        param,
                        private_name: _,
                        abstract_member: _,
                    } => visit(&param.ty),
                }
            }
            constructor.iter().for_each(|param| visit(&param.ty));
            if let Some(extends) = extends {
                extends.args.iter().for_each(&mut *visit);
            }
        }
    }
}

fn index_signature_types(
    index: &Option<crate::IndexSignature>,
    more_indexes: &[crate::IndexSignature],
    visit: &mut dyn FnMut(&Type),
) {
    for signature in crate::stored_index_signatures(index, more_indexes) {
        visit(&signature.key);
        visit(&signature.value);
    }
}

fn narrowing_check_types(check: &crate::FieldNarrowingCheck, visit: &mut dyn FnMut(&Type)) {
    let crate::FieldNarrowingCheck {
        declaration: _,
        test,
        minimal_test_target,
        message: _,
    } = check;
    if let Some(target) = minimal_test_target {
        visit(target);
    }
    match test {
        crate::FieldNarrowingTest::Shape(ty) => visit(ty),
        crate::FieldNarrowingTest::Interface(interface) => {
            let crate::InterfaceNarrowingTest {
                index,
                more_indexes,
                members,
                methods: _,
                call,
                non_shape_carriers,
                shape_allowed: _,
                nullable: _,
                undefined: _,
            } = interface;
            index_signature_types(index, more_indexes, visit);
            members.values().for_each(|member| visit(&member.ty));
            if let Some(call) = call {
                visit(call);
            }
            for carrier in non_shape_carriers {
                match carrier {
                    crate::InterfaceCarrier::Array(element)
                    | crate::InterfaceCarrier::Function(element)
                    | crate::InterfaceCarrier::Set(element) => visit(element),
                    crate::InterfaceCarrier::Map(key, value) => {
                        visit(key);
                        visit(value);
                    }

                    crate::InterfaceCarrier::Number
                    | crate::InterfaceCarrier::Boolean
                    | crate::InterfaceCarrier::String
                    | crate::InterfaceCarrier::BigInt
                    | crate::InterfaceCarrier::Uint8Array
                    | crate::InterfaceCarrier::ArrayAny
                    | crate::InterfaceCarrier::FunctionAny
                    | crate::InterfaceCarrier::MapAny
                    | crate::InterfaceCarrier::SetAny
                    | crate::InterfaceCarrier::RegExp
                    | crate::InterfaceCarrier::RegExpMatch
                    | crate::InterfaceCarrier::RegExpMatchArray
                    | crate::InterfaceCarrier::TemporalInstant
                    | crate::InterfaceCarrier::TemporalDuration
                    | crate::InterfaceCarrier::TemporalZonedDateTime
                    | crate::InterfaceCarrier::TemporalPlainDate
                    | crate::InterfaceCarrier::TemporalPlainTime
                    | crate::InterfaceCarrier::TemporalPlainDateTime
                    | crate::InterfaceCarrier::TemporalPlainYearMonth
                    | crate::InterfaceCarrier::TemporalPlainMonthDay
                    | crate::InterfaceCarrier::ObjectShape
                    | crate::InterfaceCarrier::Url
                    | crate::InterfaceCarrier::FsStat
                    | crate::InterfaceCarrier::FsPeek
                    | crate::InterfaceCarrier::FsDirEntry
                    | crate::InterfaceCarrier::FsInfo
                    | crate::InterfaceCarrier::FsMountInfo
                    | crate::InterfaceCarrier::FsFileWriter
                    | crate::InterfaceCarrier::HttpResponse
                    | crate::InterfaceCarrier::HttpDownloadResult
                    | crate::InterfaceCarrier::SessionEntry
                    | crate::InterfaceCarrier::SessionPage => {}
                }
            }
        }
        crate::FieldNarrowingTest::NonNull
        | crate::FieldNarrowingTest::Substituted
        | crate::FieldNarrowingTest::Representation => {}
    }
}

#[doc(hidden)]
pub fn method_types(method: &MethodSig, visit: &mut dyn FnMut(&Type)) {
    for signature in &method.overloads {
        generic_types(&signature.generics, visit);
        signature.params.iter().for_each(|param| visit(&param.ty));
        visit(&signature.ret);
        if let Some(predicate) = &signature.predicate {
            visit(&predicate.asserted_type);
        }
    }

    generic_types(&method.generics, visit);
    let MethodSig {
        overloads: _,
        optional: _,
        generics: _,
        params,
        ret,
        predicate,
        private_name: _,
        abstract_member: _,
        inherited_from: _,
        reads_this: _,
        doc: _,
    } = method;
    params.iter().for_each(|param| visit(&param.ty));
    visit(ret);
    if let Some(predicate) = predicate {
        visit(&predicate.asserted_type);
    }
}

fn generic_types(generics: &GenericParameters, visit: &mut dyn FnMut(&Type)) {
    let GenericParameters {
        names: _,
        constraints,
        defaults,
    } = generics;
    constraints.values().for_each(&mut *visit);
    defaults.values().for_each(&mut *visit);
}

#[derive(Default)]
struct PackageShapeCollector {
    shapes: Vec<Shape>,
    seen: BTreeSet<Shape>,
}

impl PackageShapeCollector {
    fn collect_value(&mut self, value: &ValueSymbol) {
        match &value.kind {
            ValueKind::Function {
                overloads,
                params,
                ret,
                type_predicate,
                ..
            } => {
                for signature in overloads {
                    self.collect_signature(
                        &signature.params,
                        &signature.ret,
                        signature.predicate.as_ref(),
                    );
                }
                self.collect_signature(params, ret, type_predicate.as_ref());
            }
            ValueKind::Let { ty, .. } | ValueKind::Const { ty, .. } => self.collect_type(ty),
        }
    }

    fn collect_type_symbol(&mut self, ty: &TypeSymbol) {
        match &ty.kind {
            TypeKind::Interface {
                extends,
                methods,
                call,
                construct,
                properties,
                index,
                more_indexes,
                ..
            } => {
                for base in extends {
                    self.collect_type(base);
                }
                for index in crate::stored_index_signatures(index, more_indexes) {
                    self.collect_type(&index.value);
                }
                for method in methods.values().chain(call).chain(construct) {
                    self.collect_method(method);
                }
                for property in properties.values() {
                    self.collect_type(&property.ty);
                }
            }
            TypeKind::Class {
                fields,
                methods,
                statics,
                static_fields,
                accessors,
                static_accessors,
                constructor,
                ..
            } => {
                for field in fields.values().chain(static_fields.values()) {
                    self.collect_type(&field.ty);
                }
                for method in methods.values().chain(statics.values()) {
                    self.collect_method(method);
                }
                for acc in accessors
                    .iter()
                    .chain(static_accessors.iter().map(|entry| &entry.accessor))
                {
                    match acc {
                        AccessorSig::Getter { ret_ty, .. } => self.collect_type(ret_ty),
                        AccessorSig::Setter { param, .. } => self.collect_type(&param.ty),
                    }
                }
                for param in constructor {
                    self.collect_type(&param.ty);
                }
            }
            TypeKind::Alias { ty, .. } => self.collect_type(ty),
            TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. } => {}
        }
    }

    fn collect_namespace(&mut self, namespace: &NamespaceSymbol) {
        for value in namespace.values.values() {
            self.collect_value(value);
        }
        for ty in namespace.types.values() {
            self.collect_type_symbol(ty);
        }
        for child in namespace.namespaces.values() {
            self.collect_namespace(child);
        }
    }

    fn collect_method(&mut self, method: &MethodSig) {
        for signature in method.signatures() {
            self.collect_signature(
                &signature.params,
                &signature.ret,
                signature.predicate.as_ref(),
            );
        }
    }

    fn collect_signature(
        &mut self,
        params: &[Param],
        ret: &Type,
        predicate: Option<&crate::TypePredicate>,
    ) {
        for param in params {
            self.collect_type(&param.ty);
        }
        self.collect_type(ret);
        if let Some(predicate) = predicate {
            self.collect_type(&predicate.asserted_type);
        }
    }

    fn collect_type(&mut self, ty: &Type) {
        match ty {
            Type::TemplateLiteral { substitutions, .. } => {
                for inner in substitutions {
                    self.collect_type(inner);
                }
            }
            Type::Object { fields, .. } => {
                self.collect_shape(ty);
                for field in fields.values() {
                    self.collect_type(&field.ty);
                }
            }
            Type::Array(elem) => {
                self.collect_shape(ty);
                self.collect_type(elem);
            }
            Type::Tuple(elements) => {
                self.collect_shape(ty);
                for elem in elements.all_types() {
                    self.collect_type(elem);
                }
            }
            Type::Union(members) => {
                self.collect_shape(ty);
                for member in members {
                    self.collect_type(member);
                }
            }
            Type::Function {
                params,
                ret,
                predicate,
                ..
            } => {
                for param in params {
                    self.collect_type(param);
                }
                self.collect_type(ret);
                if let Some(predicate) = predicate {
                    self.collect_type(&predicate.asserted_type);
                }
            }
            Type::InterfaceRef { args, .. }
            | Type::ClassRef { args, .. }
            | Type::AliasRef { args, .. } => {
                for arg in args {
                    self.collect_type(arg);
                }
            }
            Type::Alias { ty, .. }
            | Type::Refined { ty, .. }
            | Type::Readonly(ty)
            | Type::KeyOf(ty) => {
                self.collect_type(ty);
            }
            Type::IndexedAccess { object, index } => {
                self.collect_type(object);
                self.collect_type(index);
            }
            Type::Mapped { .. } | Type::Conditional { .. } | Type::Intersection(_) => {
                crate::type_size::for_each_child(ty, |child| self.collect_type(child));
            }
            Type::Number
            | Type::BigInt
            | Type::BigIntLiteral(_)
            | Type::NumberLiteral(_)
            | Type::String
            | Type::StringLiteral(_)
            | Type::Uint8Array
            | Type::Boolean
            | Type::BooleanLiteral(_)
            | Type::Null
            | Type::Undefined
            | Type::Void
            | Type::Never
            | Type::Unknown
            | Type::NonPrimitive
            | Type::Error
            | Type::TypeVar(_)
            | Type::GenericParam { .. }
            | Type::NumberEnum { .. }
            | Type::StringEnum { .. } => {}
        }
    }

    fn collect_shape(&mut self, ty: &Type) {
        let Some(shape) = Shape::from_type(ty) else {
            return;
        };
        if self.seen.insert(shape.clone()) {
            self.shapes.push(shape);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValueSymbol {
    /// The symbol's own (unaliased) name within its package.
    pub name: String,
    /// The key codegen uses for cross-module symbol lookup.
    pub mangled_name: crate::MangledName,
    pub declaration_span: Span,
    pub kind: ValueKind,
    /// Exported as a type alone (`export type { f }`, `export { type f }`,
    /// `export type * from …`): `true` when every export of the name is a
    /// type-only one. Consumers may name the value in a type (`typeof f`), but
    /// cannot use it (`f()`, `const g = f`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub type_only: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    pub default: Option<DefaultValue>,
    /// Whether a caller may omit the argument. Signatures the typechecker
    /// builds from source set it for `?` and for defaulted parameters alike,
    /// but a host declaration may give only `default`, so readers ask
    /// [`Param::is_omittable`], which covers both.
    #[serde(default)]
    pub optional: bool,
    /// Callee sees `T[]`; call-site collects trailing args into a fresh array.
    pub rest: bool,
}

impl Param {
    /// Whether a caller may leave the argument out: declared `?`, or defaulted.
    pub fn is_omittable(&self) -> bool {
        self.optional || self.default.is_some()
    }
}

/// Optional fixed parameters at the end of a signature, excluding its rest slot.
#[doc(hidden)]
pub fn optional_parameter_count(params: &[Param]) -> usize {
    params
        .iter()
        .rev()
        .skip_while(|param| param.rest)
        .take_while(|param| param.is_omittable())
        .count()
}

impl Param {
    pub fn new(name: impl Into<String>, ty: Type) -> Self {
        Self {
            name: name.into(),
            ty,
            default: None,
            optional: false,
            rest: false,
        }
    }

    pub fn with_default(name: impl Into<String>, ty: Type, default: DefaultValue) -> Self {
        Self {
            name: name.into(),
            ty,
            default: Some(default),
            optional: true,
            rest: false,
        }
    }

    /// The caller may omit this parameter, supplying `undefined`.
    pub fn optional(name: impl Into<String>, ty: Type) -> Self {
        Self {
            optional: true,
            ..Self::new(name, ty)
        }
    }

    /// `ty` is the array type `T[]`. Must be last; cannot have a default.
    pub fn rest(name: impl Into<String>, ty: Type) -> Self {
        Self {
            name: name.into(),
            ty,
            default: None,
            optional: false,
            rest: true,
        }
    }

    /// Empty name signals "positional" to the diagnostic lifter.
    pub fn anon(ty: Type) -> Self {
        Self {
            name: String::new(),
            ty,
            default: None,
            optional: false,
            rest: false,
        }
    }
}

/// Lower a body-pass `TypedParam` to an exported `Param`, preserving `rest` and
/// the resolved default so cross-module callers can omit the argument.
#[doc(hidden)]
pub fn param_from_typed(p: &crate::TypedParam) -> Param {
    Param {
        name: p.name.name.clone(),
        ty: p.ty.clone(),
        default: p.default.clone(),
        optional: p.optional,
        rest: p.rest,
    }
}

/// Restricted to shapes materializable without re-evaluating arbitrary source.
/// Re-evaluated per call (matching JS/TS) — a fresh `TypedExpr` is spliced at each call site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DefaultValue {
    Undefined,
    Number(#[serde(with = "crate::artifact_f64")] f64),
    /// A number for an omitted argument that an explicit `undefined` does not
    /// share, as in JavaScript: `splice(1)` removes to the end, while
    /// `splice(1, undefined)` converts `undefined` to `0` and removes nothing.
    OmittedNumber {
        #[serde(with = "crate::artifact_f64")]
        omitted: f64,
        #[serde(with = "crate::artifact_f64")]
        undefined: f64,
    },
    /// A string for an omitted argument only: an explicit `undefined` is passed
    /// as it is, as JavaScript's `String()` is `""` while `String(undefined)`
    /// is `"undefined"`.
    OmittedString(String),
    String(String),
    Boolean(bool),
    Null,
    /// `[]` — the parameter's resolved type must be `Type::Array(_)`;
    /// signature-time validation checks this.
    EmptyArray,
    /// `{}` — the parameter's resolved type must be `Type::Object { .. }`. Synthesizes an
    /// empty object literal; absent optional fields serialize away. Used for MCP tools
    /// whose input schema marks nothing required, so a zero-arg call type-checks.
    EmptyObject,
    /// Codegen emits a `GlobalGet` at each fill-in site.
    GlobalConst(crate::MangledName),
    /// Fields mirror `TypedExprKind::{Number,String}EnumMember` so the call-site synthesizer can build that node verbatim.
    EnumVariant {
        enum_mangled: crate::MangledName,
        variant: String,
        value: EnumVariantValue,
    },
}

impl DefaultValue {
    /// Whether an explicit `undefined` argument is replaced too: by the default,
    /// as for a JavaScript default parameter, or by `OmittedNumber`'s
    /// `undefined` value.
    pub fn replaces_undefined(&self) -> bool {
        !matches!(self, Self::OmittedString(_))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EnumVariantValue {
    Number(#[serde(with = "crate::artifact_f64")] f64),
    String(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum ValueKind {
    Function {
        /// Additional callable signatures, in overload-resolution order after the
        /// primary signature. Kept flat so metadata cannot nest overload sets.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        overloads: Vec<MethodOverload>,
        /// Names appear inside `params`/`ret` as `Type::Var(name)`, resolved per call site by `TypeParamSubstitution`.
        generics: GenericParameters,
        params: Vec<Param>,
        ret: Type,
        /// Type-guard (`x is T`); inferer copies this into `Type::Function` at each reference site.
        type_predicate: Option<crate::TypePredicate>,
        doc: Option<crate::DocComment>,
    },
    Let {
        /// Resolved type of the binding. `Type::Error` when the annotation
        /// was missing or unresolvable — the originating diagnostic is in
        /// the diagnostics list.
        ty: Type,
        doc: Option<crate::DocComment>,
    },
    Const {
        ty: Type,
        doc: Option<crate::DocComment>,
    },
}

impl ValueKind {
    /// Every callable signature of a function value, primary first then overloads.
    pub fn function_signatures(&self) -> Option<Vec<MethodOverload>> {
        let Self::Function {
            overloads,
            generics,
            params,
            ret,
            type_predicate,
            ..
        } = self
        else {
            return None;
        };
        let mut signatures = Vec::with_capacity(1usize.saturating_add(overloads.len()));
        signatures.push(MethodOverload {
            generics: generics.clone(),
            params: params.clone(),
            ret: ret.clone(),
            predicate: type_predicate.clone(),
        });
        signatures.extend(overloads.iter().cloned());
        Some(signatures)
    }
}

/// Ordered type parameter names with their optional upper bounds and defaults.
/// Keeping bounds and defaults beside the names preserves unused parameters in
/// exported signatures.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GenericParameters {
    pub names: Vec<String>,
    pub constraints: Box<BTreeMap<String, Type>>,
    /// The default each type parameter declares (`<T = string>`), expressed in
    /// the declaration's own type parameters. A later parameter's default may
    /// name an earlier one via `Type::TypeVar`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub defaults: Box<BTreeMap<String, Type>>,
}

impl std::ops::Deref for GenericParameters {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.names
    }
}

impl GenericParameters {
    /// Whether there are no type parameters.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Construct parameters known to have no bounds or defaults, such as
    /// built-in declarations. Parsed declarations must resolve and retain
    /// their bounds and defaults.
    pub fn unconstrained(names: Vec<String>) -> Self {
        Self {
            names,
            constraints: Box::default(),
            defaults: Box::default(),
        }
    }
    #[doc(hidden)]
    pub fn select_names(&self, names: &[String]) -> Self {
        let select = |entries: &BTreeMap<String, Type>| {
            Box::new(
                names
                    .iter()
                    .filter_map(|name| entries.get(name).map(|ty| (name.clone(), ty.clone())))
                    .collect(),
            )
        };
        Self {
            names: names.to_vec(),
            constraints: select(&self.constraints),
            defaults: select(&self.defaults),
        }
    }
}

impl<'a> IntoIterator for &'a GenericParameters {
    type Item = &'a String;
    type IntoIter = std::slice::Iter<'a, String>;

    fn into_iter(self) -> Self::IntoIter {
        self.names.iter()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypeSymbol {
    pub name: String,
    /// Same role as `ValueSymbol::mangled_name`, for the type namespace.
    pub mangled_name: crate::MangledName,
    pub declaration_span: Span,
    pub kind: TypeKind,
    /// Exported as a type alone (`export type { C }`, `export { type C }`,
    /// `export type * from …`). Meaningful for value-bearing types (`Class`,
    /// `NumberEnum`, `StringEnum`): consumers may use the type (`let x: C`,
    /// `typeof C`), but cannot use its value (`new C()`, `C.s`, `E.A`,
    /// `x instanceof C`, `class D extends C`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub type_only: bool,
}

// `Interface` carries an optional `DocComment` which makes
// the enum non-trivial in size; the enum is rarely instantiated in
// hot paths so the variance is acceptable.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TypeKind {
    /// Single declaration site per name; resolved bases accompany flattened members.
    /// Codegen has no Wasm representation for the interface itself; it only drives method dispatch.
    Interface {
        /// Declared bases in source order, expressed in this interface's type parameters.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extends: Vec<Type>,
        generics: GenericParameters,
        methods: BTreeMap<String, MethodSig>,
        /// The call signature `(params): ret;`, with its overloads. Kept apart
        /// from `methods`: any string can name a method, so no member name can
        /// stand for a signature.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<MethodSig>,
        /// The construct signature `new (params): ret;`, with its overloads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        construct: Option<MethodSig>,
        /// Read via `expr.name` (not `expr.name()`). Writable unless the
        /// declaration carries a `readonly` modifier (`PropertySig.readonly`).
        /// A name also present in `methods` has both the callable contract and
        /// these additional constraints on the callable value.
        properties: BTreeMap<String, PropertySig>,
        index: Option<crate::IndexSignature>,
        /// The signatures beside `index`, as on `Type::Object`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        more_indexes: Vec<crate::IndexSignature>,
        dispatch: Dispatch,
        doc: Option<crate::DocComment>,
    },
    /// Auto-numbered at bind time (source AST stores `None`; bound form holds the resolved value).
    NumberEnum {
        #[serde(with = "crate::artifact_f64::pairs")]
        variants: Vec<(String, f64)>,
        doc: Option<crate::DocComment>,
    },
    /// Every variant must have an explicit initializer; auto-numbering doesn't apply.
    StringEnum {
        variants: Vec<(String, String)>,
        doc: Option<crate::DocComment>,
    },
    /// Stored `ty` is the fully resolved alias body. At use sites the inferer wraps the result in
    /// `Type::Alias { name, args, ty }` so the alias label flows through `Display`.
    Alias {
        generics: GenericParameters,
        ty: Type,
        doc: Option<crate::DocComment>,
    },
    /// A `class` declaration. Nominal (`Type::ClassRef` keys on the symbol's mangled name).
    /// Single inheritance via `extends`; `implements` is structural conformance only.
    /// Privacy is enforced at the access site (module-scoped), not by stripping here.
    /// A built-in class's `private` field named `[[Name]]` is an internal slot,
    /// never part of its TypeScript surface ([`is_internal_slot`]).
    /// A private name (`#x`) is keyed with its `#`, its signature flagged
    /// `private_name` ([`crate::TypedClassDecl`] says what it means); it is
    /// not part of the TypeScript surface either.
    /// Methods are always vtable-dispatched (overrides slot into the inherited index),
    /// so there is no per-class `dispatch` — unlike `Interface`, where the prelude opts
    /// into direct/static dispatch.
    ///
    /// A front end may list a static the class inherits as one of its own, so
    /// that a use through the class (`Sub.create()`) names an entry of the
    /// class's own. Such a static carries [`MethodSig::inherited_from`] or its
    /// counterpart on a field or an accessor.
    Class {
        /// Declared `abstract`, whatever its members: a consumer's `new C()` is
        /// an error (TS2511). A declaration written before this field marks
        /// only the abstract members, so read
        /// [`TypeKind::is_abstract_class`] instead. Codegen reads neither.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        abstract_class: bool,
        /// Class-level type parameters, erased at codegen (every `T`-typed slot
        /// is a boxed value slot). Substituted at use sites from the
        /// `ClassRef`'s args.
        generics: GenericParameters,
        fields: BTreeMap<String, FieldSig>,
        /// Runtime read guards for fields whose declaration narrows an inherited
        /// slot. Carried across packages because the consumer reconstructs the
        /// class layout and emits its reads independently.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        narrowing_checks: BTreeMap<String, crate::FieldNarrowingCheck>,
        methods: BTreeMap<String, MethodSig>,
        /// Per-method visibility, keyed alongside `methods` (kept separate so
        /// `MethodSig` stays shared with interfaces, which have no visibility).
        method_visibility: BTreeMap<String, crate::Visibility>,
        /// Accessor functions (`get`/`set`) — one entry each, mirroring the typed
        /// AST. A property's read type (getter) and write type (setter) are
        /// independent; the property itself is also in `fields` (its read type) for
        /// the type system. Carries the setter's parameter name + type so the
        /// public surface (docs, `.d.ts`) renders the full signature.
        accessors: Vec<AccessorSig>,
        /// Effective constructor parameter signature, including inherited parameters.
        constructor: Vec<Param>,
        /// A `private` constructor may be called, and the class extended, only in
        /// the module that declares the class.
        /// A `protected` constructor may be called within the class and its
        /// subclasses. The class may be extended across packages.
        #[serde(default, skip_serializing_if = "crate::Visibility::is_public")]
        constructor_visibility: crate::Visibility,
        /// Static methods — self-less functions dispatched by name on the class
        /// object (`Class#static#name`), never through the vtable. Inherited down
        /// the `extends` chain by name resolution at the use site.
        #[serde(default)]
        statics: BTreeMap<String, MethodSig>,
        /// Per-static-method visibility, mirroring `method_visibility`.
        #[serde(default)]
        static_visibility: BTreeMap<String, crate::Visibility>,
        /// Static fields, backed by module globals (`Class#static#name`). `readonly`
        /// is declaration-driven; a mutable one is writable through the class name.
        #[serde(default)]
        static_fields: BTreeMap<String, FieldSig>,
        /// Static accessors (`static get`/`static set`) — one entry per half,
        /// each naming the self-less function exported by the package's module.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        static_accessors: Vec<StaticAccessorSig>,
        /// Resolved parent class, if any.
        extends: Option<ClassExtends>,
        /// Resolved interfaces this class declares it implements.
        implements: Vec<crate::MangledName>,
        doc: Option<crate::DocComment>,
    },
    // `String` is absent — it's an intrinsic declared per-consumer via `declare_intrinsic_types`.
}

impl TypeKind {
    /// Whether a class declares a private name (`#x`, `#m()`, `get #p()`,
    /// `static #s`).
    pub fn has_private_names(&self) -> bool {
        let TypeKind::Class {
            fields,
            methods,
            statics,
            static_fields,
            accessors,
            static_accessors,
            ..
        } = self
        else {
            return false;
        };
        fields
            .values()
            .chain(static_fields.values())
            .any(|field| field.private_name)
            || methods
                .values()
                .chain(statics.values())
                .any(|method| method.private_name)
            || accessors
                .iter()
                .chain(static_accessors.iter().map(|entry| &entry.accessor))
                .any(AccessorSig::private_name)
    }

    /// Whether a class is abstract: declared so, or with an abstract member of
    /// its own.
    pub fn is_abstract_class(&self) -> bool {
        let TypeKind::Class {
            abstract_class,
            fields,
            methods,
            accessors,
            ..
        } = self
        else {
            return false;
        };
        *abstract_class
            || fields.values().any(|field| field.abstract_property)
            || methods.values().any(|method| method.abstract_member)
            || accessors.iter().any(AccessorSig::abstract_member)
    }

    /// Whether an interface declares a call or construct signature.
    pub fn has_signature(&self) -> bool {
        matches!(
            self,
            TypeKind::Interface { call: Some(_), .. }
                | TypeKind::Interface {
                    construct: Some(_),
                    ..
                }
        )
    }

    /// The method or signature `key` names on an interface.
    pub fn interface_member(&self, key: crate::MemberKey<'_>) -> Option<&MethodSig> {
        let TypeKind::Interface {
            methods,
            call,
            construct,
            ..
        } = self
        else {
            return None;
        };
        match key {
            crate::MemberKey::Named(name) => methods.get(name),
            crate::MemberKey::Call => call.as_ref(),
            crate::MemberKey::Construct => construct.as_ref(),
        }
    }

    /// An interface's methods, then its call and construct signatures.
    pub fn interface_members(&self) -> impl Iterator<Item = (crate::MemberKey<'_>, &MethodSig)> {
        let (methods, call, construct) = match self {
            TypeKind::Interface {
                methods,
                call,
                construct,
                ..
            } => (Some(methods), call.as_ref(), construct.as_ref()),
            _ => (None, None, None),
        };
        methods
            .into_iter()
            .flatten()
            .map(|(name, sig)| (crate::MemberKey::Named(name), sig))
            .chain(call.map(|sig| (crate::MemberKey::Call, sig)))
            .chain(construct.map(|sig| (crate::MemberKey::Construct, sig)))
    }
}

/// A class's resolved `extends` clause. Parent and type args are one fact:
/// every chain walker that hops to the parent must zip `args` against the
/// parent's generics, so they travel together.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassExtends {
    pub parent: crate::MangledName,
    /// Type args applied to the parent's generics; may mention the child's own
    /// generics. Empty for a non-generic parent.
    pub args: Vec<Type>,
}

impl ClassExtends {
    /// Extends a non-generic parent.
    pub fn plain(parent: crate::MangledName) -> Self {
        Self {
            parent,
            args: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dispatch {
    /// Codegen pushes the receiver as the first argument before calling the prelude wrapper.
    Direct,
    /// Codegen evaluates the receiver (for side effects) and drops it, then calls with only user args.
    Static,
    /// `call_ref` via a funcref loaded from the receiver's vtable slot.
    VTable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MethodSig {
    /// Additional callable signatures, in overload-resolution order after the
    /// primary signature on this method. Kept flat so metadata cannot nest overload sets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overloads: Vec<MethodOverload>,
    /// Declared `m?(…)`: the member may be absent, so a call goes through `?.`.
    #[serde(default)]
    pub optional: bool,
    pub generics: GenericParameters,
    pub params: Vec<Param>,
    pub ret: Type,
    /// Guard or assertion predicate (`x is T`, `this is T`, `asserts x is T`,
    /// `asserts x`, `asserts this is T`, `asserts this`); `None` for ordinary
    /// methods.
    pub predicate: Option<crate::TypePredicate>,
    /// A class's private method or static (`#m()`, `static #m()`); never
    /// set on an interface's method. See [`crate::TypedClassDecl`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private_name: bool,
    /// A class's abstract method (`abstract m(): T;`), which defines nothing on
    /// the class's prototype; never set on an interface's method. See
    /// [`crate::TypedClassDecl`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub abstract_member: bool,
    /// For a static the class lists though it inherits it, the class that
    /// declares it. A declaration written for a type checker leaves the static
    /// out, so the checker finds it up the `extends` chain, with the declaring
    /// class's visibility and optionality. So a front end sets it only where
    /// the class's parent declares the static or lists it too. A use through
    /// the listing class still names that class's own entry, which codegen
    /// imports as any static's. Never set on an instance or interface method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<crate::MangledName>,
    /// Whether a static method uses its own `this` or `super` (a call or write
    /// through `super` runs with that same `this`). Its parameters' defaults,
    /// the arrow functions inside it, and a nested class's `extends` clause and
    /// computed keys count. A nested function or class member with a `this` of
    /// its own doesn't.
    ///
    /// JavaScript binds a static's `this` to the class it is called through, so
    /// only a static that doesn't use it gives the same result through a
    /// subclass or as a plain function. A consumer may then call the package's
    /// `<class>#static#<name>` directly. A static listed with `inherited_from`
    /// has the flag of the static it inherits. Only a consumer's front end
    /// reads the flag. Never set on an instance or interface method.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads_this: bool,
    pub doc: Option<crate::DocComment>,
}

/// One additional signature of an overloaded function or method. Optionality and
/// documentation belong to the symbol, not to an individual signature.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MethodOverload {
    pub generics: GenericParameters,
    pub params: Vec<Param>,
    pub ret: Type,
    pub predicate: Option<crate::TypePredicate>,
}

impl MethodSig {
    pub fn signatures(&self) -> impl Iterator<Item = MethodSig> + '_ {
        std::iter::once(MethodOverload {
            generics: self.generics.clone(),
            params: self.params.clone(),
            ret: self.ret.clone(),
            predicate: self.predicate.clone(),
        })
        .chain(self.overloads.iter().cloned())
        .map(|signature| MethodSig {
            overloads: Vec::new(),
            optional: self.optional,
            generics: signature.generics,
            params: signature.params,
            ret: signature.ret,
            predicate: signature.predicate,
            private_name: self.private_name,
            abstract_member: self.abstract_member,
            inherited_from: self.inherited_from.clone(),
            reads_this: self.reads_this,
            doc: self.doc.clone(),
        })
    }

    #[doc(hidden)]
    pub fn from_function_type(ty: &Type, optional_member: bool) -> Option<Self> {
        if let Type::Intersection(members) = ty.peel() {
            let mut members = members.iter();
            let mut result = Self::from_function_type(members.next()?, optional_member)?;
            for member in members {
                result.append_signatures(Self::from_function_type(member, optional_member)?);
            }
            return Some(result);
        }
        let Type::Function {
            generics,
            params,
            ret,
            predicate,
            has_rest,
            optional,
        } = ty.peel()
        else {
            return None;
        };
        let fixed = params.len().saturating_sub(usize::from(*has_rest));
        Some(Self {
            overloads: Vec::new(),
            optional: optional_member,
            generics: generics.clone(),
            params: params
                .iter()
                .enumerate()
                .map(|(position, ty)| Param {
                    name: format!("arg{position}"),
                    ty: ty.clone(),
                    default: None,
                    optional: position < fixed && position >= fixed.saturating_sub(*optional),
                    rest: *has_rest && position == fixed,
                })
                .collect(),
            ret: (**ret).clone(),
            predicate: predicate.as_deref().cloned(),
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        })
    }

    /// This signature as a function type, keeping its own type parameters
    /// (the primary signature; overloads are not included).
    #[doc(hidden)]
    pub fn function_type(&self) -> Type {
        Type::Function {
            generics: self.generics.clone(),
            optional: optional_parameter_count(&self.params),
            has_rest: self.params.last().is_some_and(|param| param.rest),
            params: self.params.iter().map(|param| param.ty.clone()).collect(),
            ret: Box::new(self.ret.clone()),
            predicate: self.predicate.clone().map(Box::new),
        }
    }

    #[doc(hidden)]
    pub fn try_map_types<E>(
        &mut self,
        mut map: impl FnMut(&Type) -> Result<Type, E>,
    ) -> Result<(), E> {
        try_map_generic_types(&mut self.generics, &mut map)?;
        for param in &mut self.params {
            param.ty = map(&param.ty)?;
        }
        self.ret = map(&self.ret)?;
        if let Some(predicate) = &mut self.predicate {
            predicate.asserted_type = map(&predicate.asserted_type)?;
        }
        for signature in &mut self.overloads {
            try_map_generic_types(&mut signature.generics, &mut map)?;
            for param in &mut signature.params {
                param.ty = map(&param.ty)?;
            }
            signature.ret = map(&signature.ret)?;
            if let Some(predicate) = &mut signature.predicate {
                predicate.asserted_type = map(&predicate.asserted_type)?;
            }
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn append_signatures(&mut self, other: MethodSig) {
        for signature in other.signatures() {
            self.overloads.push(MethodOverload {
                generics: signature.generics,
                params: signature.params,
                ret: signature.ret,
                predicate: signature.predicate,
            });
        }
        self.optional &= other.optional;
    }
}

fn try_map_generic_types<E>(
    generics: &mut GenericParameters,
    map: &mut impl FnMut(&Type) -> Result<Type, E>,
) -> Result<(), E> {
    let GenericParameters {
        names: _,
        constraints,
        defaults,
    } = generics;
    for bound in constraints.values_mut() {
        *bound = map(bound)?;
    }
    for default in defaults.values_mut() {
        *default = map(default)?;
    }
    Ok(())
}

/// One accessor function on a class property. Getter and setter are independent
/// (TS 4.3+): a property may declare a getter, a setter, or both, and their types
/// need not match. The setter carries its parameter (name + write type).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AccessorSig {
    Getter {
        name: String,
        ret_ty: Type,
        /// A private name (`get #x()`). See [`crate::TypedClassDecl`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private_name: bool,
        /// `abstract get x(): T;`, which defines nothing on the prototype. See
        /// [`crate::TypedClassDecl`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        abstract_member: bool,
    },
    Setter {
        name: String,
        param: Param,
        /// A private name (`set #x(v)`). See [`crate::TypedClassDecl`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private_name: bool,
        /// `abstract set x(v: T);`, which defines nothing on the prototype. See
        /// [`crate::TypedClassDecl`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        abstract_member: bool,
    },
}

impl AccessorSig {
    pub fn name(&self) -> &str {
        match self {
            AccessorSig::Getter { name, .. } | AccessorSig::Setter { name, .. } => name,
        }
    }

    pub fn private_name(&self) -> bool {
        match self {
            AccessorSig::Getter { private_name, .. } | AccessorSig::Setter { private_name, .. } => {
                *private_name
            }
        }
    }

    pub fn abstract_member(&self) -> bool {
        match self {
            AccessorSig::Getter {
                abstract_member, ..
            }
            | AccessorSig::Setter {
                abstract_member, ..
            } => *abstract_member,
        }
    }
}

/// One static accessor half on a class (`static get size()`, `static set size(v)`).
///
/// Each half is lowered to an ordinary self-less function in the declaring
/// package's module under [`Self::function`] (conventionally
/// `<class>#static#<name>#<get>` and `#<set>`). A consumer's read calls the
/// getter's `function`, and a write calls the setter's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StaticAccessorSig {
    pub accessor: AccessorSig,
    pub function: crate::MangledName,
    pub visibility: crate::Visibility,
    /// The class that declares this getter or setter, when the class lists it
    /// though it inherits it. An inherited static field may be listed as a
    /// getter and a setter, and this is then the class that declares the field.
    /// See [`MethodSig::inherited_from`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<crate::MangledName>,
    /// Whether this getter or setter uses its own `this` or `super`; each half
    /// has its own flag. See [`MethodSig::reads_this`]. The flag says nothing
    /// about a half that stands for an inherited static field: in JavaScript a
    /// write through a subclass gives that subclass a property of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads_this: bool,
    pub doc: Option<crate::DocComment>,
}

/// `readonly` mirrors the declared modifier and forbids writes through the
/// interface (shallow — it does not affect assignability). Optional properties
/// widen reads to `T | undefined`.
///
/// `intrinsic` marks a member codegen emits inline as an instruction sequence
/// (`String#length`/`Array#length` → payload `struct.get` + `array.len`): no
/// getter exists to import, and the emitter owns its lowering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertySig {
    pub ty: Type,
    pub readonly: bool,
    pub optional: bool,
    #[serde(default)]
    pub intrinsic: bool,
    pub doc: Option<crate::DocComment>,
}

/// Whether a field of the class `owner` (its mangled name) is a built-in
/// class's internal slot (`[[MapData]]`).
///
/// The rule, part of the [`TypeKind::Class`] contract: a `private` field named
/// `[[Name]]` of a class Submilli declares (the prelude or a `submilli:`
/// module, [`crate::mangle::is_builtin`]) is an internal slot, as the
/// specification names them. An internal slot is never part of the class's
/// TypeScript surface: no front end shows it (a `.d.ts` rendering leaves it
/// out, so the class stays structural), and no script reads, writes or
/// enumerates it.
///
/// The name alone does not make a slot: a script's or package's class may
/// declare `private "[[x]]" = 1`, an ordinary private field TypeScript sees.
/// A real `private` member of a built-in class, named as an identifier, also
/// stays one.
pub fn is_internal_slot(owner: &str, name: &str, field: &FieldSig) -> bool {
    crate::mangle::is_builtin_name(owner)
        && field.visibility == crate::Visibility::Private
        && is_internal_slot_name(name)
}

/// Whether `name` has an internal slot's form, `[[Name]]`.
pub fn is_internal_slot_name(name: &str) -> bool {
    name.len() > 4 && name.starts_with("[[") && name.ends_with("]]")
}

/// A class instance field. Unlike [`PropertySig`], a field may be mutable and carries
/// `visibility`; `readonly` fields are writeable only inside the declaring constructor.
/// Optional fields widen reads to `T | undefined`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldSig {
    pub ty: Type,
    pub visibility: crate::Visibility,
    pub readonly: bool,
    pub optional: bool,
    /// Declared as a bodyless optional method (`f?(): T;`), which a subclass
    /// may override with a method.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub method: bool,
    /// `true` when this field shadows a method or accessor declared on a class
    /// in the inheritance chain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub over_prototype: bool,
    /// Declared as an abstract property (`abstract x: T;`), which defines no
    /// storage on this class; a subclass defines the property or implements it
    /// with an accessor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub abstract_property: bool,
    /// A private field or static (`#x`, `static #s`), or the property field
    /// of a private accessor (`get #x()`). See [`crate::TypedClassDecl`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private_name: bool,
    /// The class that declares this static field, when the class lists it
    /// though it inherits it. See [`MethodSig::inherited_from`]. Never set on
    /// an instance field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<crate::MangledName>,
    pub doc: Option<crate::DocComment>,
}

/// No runtime representation; member resolution is fully static.
/// Recursive derived operations require the containing declaration's successful
/// [`PackageDeclaration::check_type_limits`] check since its last mutation.
/// Namespaced types are also mirrored into `PackageDeclaration::types` under their full dotted key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamespaceSymbol {
    pub name: String,
    /// Shared by every export of this namespace; children extend it via `mangle::extend`.
    pub mangled_prefix: crate::MangledName,
    /// Synthetic span for prelude namespaces.
    pub declaration_span: Span,
    pub values: BTreeMap<String, ValueSymbol>,
    /// Also mirrored into `PackageDeclaration::types` under the full dotted key for `lookup_named_type`.
    pub types: BTreeMap<String, TypeSymbol>,
    pub namespaces: BTreeMap<String, NamespaceSymbol>,
    pub doc: Option<crate::DocComment>,
}

impl Drop for NamespaceSymbol {
    fn drop(&mut self) {
        drop_namespace_children(&mut self.namespaces);
    }
}

fn drop_namespace_children(namespaces: &mut BTreeMap<String, NamespaceSymbol>) {
    if namespaces.is_empty() {
        return;
    }
    let mut pending = Vec::new();
    if pending.try_reserve(1).is_err() {
        drop_namespace_children_without_allocation(namespaces);
        return;
    }
    pending.push(std::mem::take(namespaces).into_values());
    while let Some(siblings) = pending.last_mut() {
        let Some(mut child) = siblings.next() else {
            pending.pop();
            continue;
        };
        if child.namespaces.is_empty() {
            continue;
        }
        if pending.try_reserve(1).is_err() {
            drop_namespace_children_without_allocation(&mut child.namespaces);
        } else {
            pending.push(std::mem::take(&mut child.namespaces).into_values());
        }
        // Each child now owns no namespaces, so its Drop cannot recurse.
    }
}

fn drop_namespace_children_without_allocation(namespaces: &mut BTreeMap<String, NamespaceSymbol>) {
    // Under memory pressure, repeatedly find and remove a leaf. This is slower
    // than the iterator stack but needs neither allocation nor native recursion.
    while !namespaces.is_empty() {
        let mut branch = &mut *namespaces;
        // Descend through first children until one is a leaf, and remove it.
        while let Some(entry) = branch.first_entry() {
            if entry.get().namespaces.is_empty() {
                entry.remove();
                break;
            }
            branch = &mut entry.into_mut().namespaces;
        }
    }
}

#[cfg(test)]
mod type_limit_checks {
    use std::collections::BTreeMap;

    use super::*;
    use crate::compiler_limits::MAX_TYPE_DEPTH;
    use crate::type_size::TypeTooLarge;

    fn nested(depth: u32) -> Type {
        (1..depth).fold(Type::Number, |inner, _| Type::Array(Box::new(inner)))
    }

    fn namespace(name: &str) -> NamespaceSymbol {
        NamespaceSymbol {
            name: name.into(),
            mangled_prefix: crate::mangle::prelude(name),
            declaration_span: Span::at(crate::FileId(0)),
            values: BTreeMap::new(),
            types: BTreeMap::new(),
            namespaces: BTreeMap::new(),
            doc: None,
        }
    }

    fn alias(ty: Type) -> TypeSymbol {
        TypeSymbol {
            name: "Deep".into(),
            mangled_name: crate::mangle::prelude("Deep"),
            declaration_span: Span::at(crate::FileId(0)),
            kind: TypeKind::Alias {
                generics: Default::default(),
                ty,
                doc: None,
            },
            type_only: false,
        }
    }

    #[test]
    fn namespace_cleanup_can_run_without_allocating_a_frontier() {
        let mut child = namespace("leaf");
        for _ in 0..1_000 {
            let mut parent = namespace("branch");
            parent.namespaces.insert("child".into(), child);
            parent
                .namespaces
                .insert("sibling".into(), namespace("sibling"));
            child = parent;
        }
        drop_namespace_children_without_allocation(&mut child.namespaces);
        assert!(child.namespaces.is_empty());
    }

    #[test]
    fn a_type_in_a_nested_namespace_is_checked() {
        crate::test_support::on_compiler_stack(|| {
            let mut inner = namespace("Inner");
            inner
                .types
                .insert("Deep".into(), alias(nested(MAX_TYPE_DEPTH + 1)));
            let mut outer = namespace("Outer");
            outer.namespaces.insert("Inner".into(), inner);
            let mut declaration = PackageDeclaration::with_package("dep");
            assert_eq!(declaration.check_type_limits(), Ok(()));
            declaration.namespaces.insert("Outer".into(), outer);
            assert_eq!(declaration.check_type_limits(), Err(TypeTooLarge::Depth));
        });
    }

    #[test]
    fn interface_base_metadata_is_checked_even_without_members() {
        crate::test_support::on_compiler_stack(|| {
            let mut declaration = PackageDeclaration::with_package("dep");
            let mut symbol = alias(Type::Unknown);
            symbol.kind = TypeKind::Interface {
                extends: vec![nested(MAX_TYPE_DEPTH + 1)],
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties: BTreeMap::new(),
                index: None,
                more_indexes: Vec::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: None,
            };
            declaration.types.insert("Deep".into(), symbol);
            assert_eq!(declaration.check_type_limits(), Err(TypeTooLarge::Depth));
        });
    }

    /// A key is walked as a value is, wherever a signature is held.
    #[test]
    fn index_signature_keys_are_checked() {
        fn signature(depth: u32) -> crate::IndexSignature {
            crate::IndexSignature {
                string_keyof_includes_number: false,
                key: Box::new(nested(depth)),
                value: Box::new(Type::Number),
                readonly: false,
            }
        }
        fn interface(depth: u32) -> PackageDeclaration {
            let mut declaration = PackageDeclaration::with_package("dep");
            let mut symbol = alias(Type::Unknown);
            symbol.kind = TypeKind::Interface {
                extends: vec![],
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties: BTreeMap::new(),
                index: Some(signature(depth)),
                more_indexes: Vec::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: None,
            };
            declaration.types.insert("Deep".into(), symbol);
            declaration
        }
        fn shape(depth: u32) -> PackageDeclaration {
            let mut declaration = PackageDeclaration::with_package("dep");
            declaration.shapes.push(Shape::Object {
                fields: BTreeMap::new(),
                index: Some(signature(depth)),
                more_indexes: Vec::new(),
            });
            declaration
        }
        crate::test_support::on_compiler_stack(|| {
            for declaration in [interface, shape] {
                assert_eq!(declaration(MAX_TYPE_DEPTH).check_type_limits(), Ok(()));
                assert_eq!(
                    declaration(MAX_TYPE_DEPTH + 1).check_type_limits(),
                    Err(TypeTooLarge::Depth)
                );
            }

            let check = crate::FieldNarrowingCheck {
                declaration: None,
                test: crate::FieldNarrowingTest::Interface(crate::InterfaceNarrowingTest {
                    index: Some(signature(3)),
                    more_indexes: Vec::new(),
                    members: BTreeMap::new(),
                    methods: Default::default(),
                    call: None,
                    non_shape_carriers: Default::default(),
                    shape_allowed: true,
                    nullable: false,
                    undefined: false,
                }),
                minimal_test_target: None,
                message: String::new(),
            };
            let mut visited = Vec::new();
            narrowing_check_types(&check, &mut |ty| visited.push(ty.clone()));
            assert_eq!(visited, [nested(3), Type::Number]);
        });
    }

    #[test]
    fn runtime_declarations_are_checked() {
        crate::test_support::on_compiler_stack(|| {
            let mut declaration = PackageDeclaration::with_package("dep");
            declaration.runtime_functions.insert(
                crate::mangle::prelude("f"),
                RuntimeFunction {
                    params: vec![nested(MAX_TYPE_DEPTH)],
                    ret: Type::Void,
                    has_rest: false,
                    generic_count: 0,
                },
            );
            declaration
                .runtime_types
                .insert("Deep".into(), alias(nested(MAX_TYPE_DEPTH)));
            assert_eq!(declaration.check_type_limits(), Ok(()));
            declaration.runtime_functions.insert(
                crate::mangle::prelude("too_many_generics"),
                RuntimeFunction {
                    params: vec![],
                    ret: Type::Void,
                    has_rest: false,
                    generic_count: crate::compiler_limits::MAX_FUNCTION_PARAMS + 1,
                },
            );
            assert_eq!(declaration.check_type_limits(), Err(TypeTooLarge::Nodes));
            declaration
                .runtime_functions
                .remove(&crate::mangle::prelude("too_many_generics"));
            declaration
                .runtime_globals
                .insert(crate::mangle::prelude("g"), nested(MAX_TYPE_DEPTH + 1));
            assert_eq!(declaration.check_type_limits(), Err(TypeTooLarge::Depth));
        });
    }
}

#[cfg(test)]
mod non_finite_artifact_roundtrip {
    use super::{DefaultValue, EnumVariantValue, TypeKind};
    use crate::Type;
    use crate::types::LiteralF64;

    /// The failure [`crate::artifact_f64`] exists to prevent, at the site that
    /// makes it reachable from source: `Infinity` is a valid parameter default.
    #[test]
    fn non_finite_defaults_survive_json() {
        for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let json = serde_json::to_string(&DefaultValue::Number(value)).unwrap();
            assert!(
                !json.contains("null"),
                "non-finite default serialized to null: {json}"
            );
            let DefaultValue::Number(back) = serde_json::from_str(&json).unwrap() else {
                panic!("round-trip changed the variant: {json}");
            };
            assert_eq!(back.to_bits(), value.to_bits(), "round-trip lost {value}");
        }
    }

    #[test]
    fn finite_defaults_still_serialize_as_numbers() {
        let json = serde_json::to_string(&DefaultValue::Number(1.5)).unwrap();
        assert_eq!(json, r#"{"Number":1.5}"#);
        let DefaultValue::Number(back) = serde_json::from_str(&json).unwrap() else {
            panic!("round-trip changed the variant");
        };
        assert_eq!(back, 1.5);
    }

    #[test]
    fn non_finite_literal_types_survive_json() {
        let ty = Type::NumberLiteral(LiteralF64(f64::INFINITY));
        let json = serde_json::to_string(&ty).unwrap();
        assert_eq!(serde_json::from_str::<Type>(&json).unwrap(), ty);
    }

    #[test]
    fn non_finite_enum_values_survive_json() {
        let value = EnumVariantValue::Number(f64::INFINITY);
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(
            serde_json::from_str::<EnumVariantValue>(&json).unwrap(),
            value
        );
    }

    /// The fourth persisted `f64`, reached by `1e400` in an enum initializer.
    #[test]
    fn non_finite_enum_variants_survive_json() {
        let kind = TypeKind::NumberEnum {
            variants: vec![
                ("Huge".to_string(), f64::INFINITY),
                ("One".to_string(), 1.0),
            ],
            doc: None,
        };
        let json = serde_json::to_string(&kind).unwrap();
        assert!(
            json.contains(r#"["Huge","Infinity"]"#),
            "non-finite enum variant did not survive serialization: {json}"
        );
        let TypeKind::NumberEnum { variants, .. } = serde_json::from_str(&json).unwrap() else {
            panic!("round-trip changed the variant: {json}");
        };
        assert_eq!(variants[0].1.to_bits(), f64::INFINITY.to_bits());
        assert_eq!(variants[1].1, 1.0);
    }

    #[test]
    fn field_sig_over_prototype_serde_round_trip() {
        let plain = super::FieldSig {
            ty: Type::Number,
            visibility: crate::Visibility::Public,
            readonly: false,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert!(
            !plain_json.contains("over_prototype"),
            "false over_prototype should be omitted: {plain_json}"
        );
        assert_eq!(
            serde_json::from_str::<super::FieldSig>(&plain_json).unwrap(),
            plain
        );

        let shadowing = super::FieldSig {
            over_prototype: true,
            ..plain
        };
        let shadowing_json = serde_json::to_string(&shadowing).unwrap();
        assert!(
            shadowing_json.contains(r#""over_prototype":true"#),
            "true over_prototype should serialize: {shadowing_json}"
        );
        assert_eq!(
            serde_json::from_str::<super::FieldSig>(&shadowing_json).unwrap(),
            shadowing
        );
    }
}

#[cfg(test)]
mod field_sig_tests {
    use super::{AccessorSig, FieldSig, MethodSig, Param};
    use crate::Type;

    #[test]
    fn field_sig_abstract_property_defaults_and_round_trips() {
        let concrete = FieldSig {
            ty: Type::Number,
            visibility: crate::Visibility::Public,
            readonly: false,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        let concrete_json = serde_json::to_string(&concrete).unwrap();
        assert!(
            !concrete_json.contains("abstract_property"),
            "default false flag should be omitted from JSON: {concrete_json}"
        );
        assert_eq!(
            serde_json::from_str::<FieldSig>(&concrete_json).unwrap(),
            concrete
        );

        let abstract_field = FieldSig {
            abstract_property: true,
            ..concrete
        };
        let abstract_json = serde_json::to_string(&abstract_field).unwrap();
        assert!(
            abstract_json.contains(r#""abstract_property":true"#),
            "true flag should serialize: {abstract_json}"
        );
        assert_eq!(
            serde_json::from_str::<FieldSig>(&abstract_json).unwrap(),
            abstract_field
        );
    }

    /// SUB-2507: an older declaration without `abstract_member` reads as
    /// concrete, a concrete member writes no flag, and an abstract one round
    /// trips.
    #[test]
    fn abstract_member_defaults_and_round_trips() {
        let method = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: Vec::new(),
            ret: Type::Number,
            predicate: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
            doc: None,
        };
        let getter = AccessorSig::Getter {
            name: "x".to_string(),
            ret_ty: Type::Number,
            private_name: false,
            abstract_member: false,
        };
        let setter = AccessorSig::Setter {
            name: "x".to_string(),
            param: Param {
                name: "v".to_string(),
                ty: Type::Number,
                default: None,
                optional: false,
                rest: false,
            },
            private_name: false,
            abstract_member: false,
        };
        for json in [
            serde_json::to_string(&method).unwrap(),
            serde_json::to_string(&getter).unwrap(),
            serde_json::to_string(&setter).unwrap(),
        ] {
            assert!(!json.contains("abstract_member"), "{json}");
        }
        assert_eq!(
            serde_json::from_str::<MethodSig>(&serde_json::to_string(&method).unwrap()).unwrap(),
            method
        );

        let abstract_method = MethodSig {
            abstract_member: true,
            ..method
        };
        let json = serde_json::to_string(&abstract_method).unwrap();
        assert!(json.contains(r#""abstract_member":true"#), "{json}");
        assert_eq!(
            serde_json::from_str::<MethodSig>(&json).unwrap(),
            abstract_method
        );
        for mut accessor in [getter, setter] {
            match &mut accessor {
                AccessorSig::Getter {
                    abstract_member, ..
                }
                | AccessorSig::Setter {
                    abstract_member, ..
                } => *abstract_member = true,
            }
            let json = serde_json::to_string(&accessor).unwrap();
            assert!(json.contains(r#""abstract_member":true"#), "{json}");
            let read = serde_json::from_str::<AccessorSig>(&json).unwrap();
            assert!(read.abstract_member());
            assert_eq!(read, accessor);
        }
    }

    /// SUB-2592: the internal-slot rule keys on the owner, the privacy and the
    /// `[[Name]]` form together.
    #[test]
    fn internal_slot_rule_needs_a_built_in_owner_a_private_field_and_the_slot_form() {
        use crate::Visibility;
        let private = FieldSig {
            ty: Type::Number,
            visibility: Visibility::Private,
            readonly: false,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        let public = FieldSig {
            visibility: Visibility::Public,
            ..private.clone()
        };
        let slot =
            |owner: &str, name: &str, field: &FieldSig| super::is_internal_slot(owner, name, field);
        let prelude = crate::mangle::prelude("Map");
        let module = crate::mangle::package_symbol("submilli:temporal", "PlainDate");
        let script = crate::mangle::package_symbol("main", "Cache");
        assert!(slot(prelude.as_str(), "[[MapData]]", &private));
        assert!(slot(module.as_str(), "[[ISODate]]", &private));
        assert!(!slot(script.as_str(), "[[MapData]]", &private));
        assert!(!slot(prelude.as_str(), "[[MapData]]", &public));
        assert!(!slot(prelude.as_str(), "secret", &private));
        assert!(!slot(prelude.as_str(), "[[", &private));
        assert!(!slot(prelude.as_str(), "[[]]", &private));
        assert!(!slot(prelude.as_str(), "[[open", &private));
    }

    /// SUB-2641: `GenericParameters.defaults` omits itself when empty,
    /// deserializes from older payloads without the field, round-trips with
    /// constraints and earlier-parameter references, and flows through
    /// `select_names`, `try_map_types`, and `check_type_limits`.
    #[test]
    fn generic_parameters_defaults_round_trip_and_check_limits() {
        use std::collections::BTreeMap;

        use super::{
            Dispatch, GenericParameters, MethodOverload, PackageDeclaration, TypeKind, TypeSymbol,
            ValueKind, ValueSymbol,
        };
        use crate::{FileId, Span, mangle, type_size::TypeTooLarge};

        let plain = GenericParameters::unconstrained(vec!["T".into()]);
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert!(
            !plain_json.contains("defaults"),
            "empty defaults should be omitted: {plain_json}"
        );
        let legacy_json = r#"{"names":["T"],"constraints":{}}"#;
        assert_eq!(
            serde_json::from_str::<GenericParameters>(legacy_json).unwrap(),
            plain
        );

        let with_defaults = GenericParameters {
            names: vec!["T".into(), "U".into()],
            constraints: Box::new(BTreeMap::from([("T".into(), Type::String)])),
            defaults: Box::new(BTreeMap::from([
                ("T".into(), Type::StringLiteral("a".into())),
                ("U".into(), Type::TypeVar("T".into())),
            ])),
        };
        let json = serde_json::to_string(&with_defaults).unwrap();
        assert!(json.contains("\"defaults\""), "{json}");
        assert_eq!(
            serde_json::from_str::<GenericParameters>(&json).unwrap(),
            with_defaults
        );

        let selected = with_defaults.select_names(&["U".into()]);
        assert_eq!(selected.names, vec!["U".to_string()]);
        assert!(selected.constraints.is_empty());
        assert_eq!(selected.defaults.get("U"), Some(&Type::TypeVar("T".into())));

        let mut method = MethodSig {
            overloads: vec![MethodOverload {
                generics: with_defaults.clone(),
                params: Vec::new(),
                ret: Type::Void,
                predicate: None,
            }],
            optional: false,
            generics: with_defaults.clone(),
            params: Vec::new(),
            ret: Type::Void,
            predicate: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
            doc: None,
        };
        method
            .try_map_types(|ty| {
                Ok::<_, ()>(if *ty == Type::TypeVar("T".into()) {
                    Type::Number
                } else {
                    ty.clone()
                })
            })
            .unwrap();
        assert_eq!(method.generics.defaults.get("U"), Some(&Type::Number));
        assert_eq!(
            method.overloads[0].generics.defaults.get("U"),
            Some(&Type::Number)
        );

        let mut deep = Type::String;
        for _ in 0..=crate::compiler_limits::MAX_TYPE_DEPTH {
            deep = Type::Array(Box::new(deep));
        }
        let oversized = GenericParameters {
            names: vec!["T".into()],
            constraints: Box::default(),
            defaults: Box::new(BTreeMap::from([("T".into(), deep)])),
        };
        let span = Span::at(FileId(0));

        let mut fn_decl = PackageDeclaration::with_package("@test/fn");
        fn_decl.values.insert(
            "id".into(),
            ValueSymbol {
                name: "id".into(),
                mangled_name: mangle::package_symbol("@test/fn", "id"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: oversized.clone(),
                    params: Vec::new(),
                    ret: Type::Void,
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        assert_eq!(fn_decl.check_type_limits(), Err(TypeTooLarge::Depth));

        let mut iface_decl = PackageDeclaration::with_package("@test/iface");
        iface_decl.types.insert(
            "Box".into(),
            TypeSymbol {
                name: "Box".into(),
                mangled_name: mangle::package_symbol("@test/iface", "Box"),
                declaration_span: span,
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: oversized.clone(),
                    methods: BTreeMap::new(),
                    call: None,
                    construct: None,
                    properties: BTreeMap::new(),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        assert_eq!(iface_decl.check_type_limits(), Err(TypeTooLarge::Depth));

        let mut method_decl = PackageDeclaration::with_package("@test/method");
        method_decl.types.insert(
            "Box".into(),
            TypeSymbol {
                name: "Box".into(),
                mangled_name: mangle::package_symbol("@test/method", "Box"),
                declaration_span: span,
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: GenericParameters::default(),
                    methods: BTreeMap::from([(
                        "m".into(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: oversized,
                            params: Vec::new(),
                            ret: Type::Void,
                            predicate: None,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                    )]),
                    call: None,
                    construct: None,
                    properties: BTreeMap::new(),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        assert_eq!(method_decl.check_type_limits(), Err(TypeTooLarge::Depth));
    }

    #[test]
    fn collect_shapes_walks_class_method_predicate_asserted_type() {
        use super::{PackageDeclaration, TypeKind, TypeSymbol};
        use std::collections::BTreeMap;
        let obj = |field: &str| Type::Object {
            fields: BTreeMap::from([(field.into(), crate::ObjectField::required(Type::Number))]),
            index: None,
            more_indexes: Vec::new(),
        };
        let pred_method = |field: &str| MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: Vec::new(),
            ret: Type::Boolean,
            predicate: Some(crate::TypePredicate {
                parameter_index: 0,
                asserted_type: obj(field),
                kind: crate::PredicateKind::Guard,
                subject: crate::PredicateSubject::This,
            }),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
            doc: None,
        };
        let mut defs = PackageDeclaration::with_package("@test/tree");
        defs.types.insert(
            "Node".into(),
            TypeSymbol {
                name: "Node".into(),
                mangled_name: crate::mangle::package_symbol("@test/tree", "Node"),
                declaration_span: crate::Span::new(crate::FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::from([(
                        "propFn".into(),
                        FieldSig {
                            ty: Type::Function {
                                generics: Default::default(),
                                params: Vec::new(),
                                ret: Box::new(Type::Boolean),
                                predicate: Some(Box::new(crate::TypePredicate {
                                    parameter_index: 0,
                                    asserted_type: obj("fromFn"),
                                    kind: crate::PredicateKind::Guard,
                                    subject: crate::PredicateSubject::This,
                                })),
                                has_rest: false,
                                optional: 0,
                            },
                            visibility: crate::Visibility::Public,
                            readonly: false,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            private_name: false,
                            inherited_from: None,
                            doc: None,
                        },
                    )]),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::from([("isLeaf".into(), pred_method("value"))]),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: crate::Visibility::Public,
                    statics: BTreeMap::from([("isStatic".into(), pred_method("fromStatic"))]),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: Vec::new(),
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );
        let shapes = defs.collect_shapes();
        for expected in ["value", "fromStatic", "fromFn"] {
            assert!(
                shapes.iter().any(|shape| matches!(
                    shape,
                    crate::Shape::Object { fields, .. } if fields.contains_key(expected)
                )),
                "expected asserted object shape `{expected}` in {shapes:?}"
            );
        }
    }

    /// SUB-2683, SUB-2684: an older declaration without `abstract_class` or
    /// `inherited_from` reads as a concrete class of its own statics, an unset
    /// field isn't written, and a set one round trips.
    #[test]
    fn abstract_class_and_inherited_from_default_and_round_trip() {
        let concrete = r#"{"Class":{
            "generics":{"names":[],"constraints":{}},"fields":{},"methods":{},
            "method_visibility":{},"accessors":[],"constructor":[],
            "statics":{"make":{"generics":{"names":[],"constraints":{}},"params":[],
                "ret":"Number","predicate":null,"doc":null}},
            "static_fields":{"label":{"ty":"String","visibility":"Public",
                "readonly":false,"optional":true,"doc":null}},
            "static_accessors":[{"accessor":{"Getter":{"name":"size","ret_ty":"Number"}},
                "function":"@test/base#Sub#static#size#<get>","visibility":"Public",
                "doc":null}],
            "extends":null,"implements":[],"doc":null}}"#;
        let mut kind: super::TypeKind = serde_json::from_str(concrete).unwrap();
        assert!(!kind.is_abstract_class());
        let json = serde_json::to_string(&kind).unwrap();
        assert!(!json.contains("abstract_class"), "{json}");
        assert!(!json.contains("inherited_from"), "{json}");

        let super::TypeKind::Class {
            abstract_class,
            statics,
            static_fields,
            static_accessors,
            ..
        } = &mut kind
        else {
            panic!("a class");
        };
        let base = Some(crate::mangle::package_symbol("@test/base", "Base"));
        *abstract_class = true;
        statics.get_mut("make").unwrap().inherited_from = base.clone();
        static_fields.get_mut("label").unwrap().inherited_from = base.clone();
        static_accessors[0].inherited_from = base;
        assert!(kind.is_abstract_class());
        let json = serde_json::to_string(&kind).unwrap();
        assert!(json.contains(r#""abstract_class":true"#), "{json}");
        assert_eq!(
            json.matches(r##""inherited_from":"@test/base#Base""##)
                .count(),
            3,
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<super::TypeKind>(&json).unwrap(),
            kind
        );
    }

    /// SUB-2682: a static of an older declaration without `reads_this` doesn't
    /// read `this`, an unset flag isn't written, and a set one round trips and
    /// reaches each of an overloaded static's signatures.
    #[test]
    fn reads_this_defaults_and_round_trips() {
        let plain = r#"{"Class":{
            "generics":{"names":[],"constraints":{}},"fields":{},"methods":{},
            "method_visibility":{},"accessors":[],"constructor":[],
            "statics":{"describe":{
                "overloads":[{"generics":{"names":[],"constraints":{}},"params":[],
                    "ret":"String","predicate":null}],
                "generics":{"names":[],"constraints":{}},"params":[],
                "ret":"Number","predicate":null,"doc":null}},
            "static_accessors":[{"accessor":{"Getter":{"name":"size","ret_ty":"Number"}},
                "function":"@test/base#Base#static#size#<get>","visibility":"Public",
                "doc":null}],
            "extends":null,"implements":[],"doc":null}}"#;
        let mut kind: super::TypeKind = serde_json::from_str(plain).unwrap();
        let json = serde_json::to_string(&kind).unwrap();
        assert!(!json.contains("reads_this"), "{json}");

        let super::TypeKind::Class {
            statics,
            static_accessors,
            ..
        } = &mut kind
        else {
            panic!("a class");
        };
        let describe = statics.get_mut("describe").unwrap();
        assert!(!describe.reads_this);
        assert!(!static_accessors[0].reads_this);
        describe.reads_this = true;
        static_accessors[0].reads_this = true;
        assert_eq!(describe.signatures().count(), 2);
        assert!(describe.signatures().all(|signature| signature.reads_this));

        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json.matches(r#""reads_this":true"#).count(), 2, "{json}");
        assert_eq!(
            serde_json::from_str::<super::TypeKind>(&json).unwrap(),
            kind
        );
    }

    /// SUB-2643: `TypeKind::Class.static_accessors` omits itself when empty,
    /// deserializes from older payloads without the field, round-trips with
    /// visibility/doc/function/private_name, participates in `has_private_names`,
    /// `check_type_limits`, and `collect_shapes`.
    #[test]
    fn static_accessors_round_trip_omit_empty_and_enforce_limits() {
        use std::collections::BTreeMap;

        use super::{
            AccessorSig, GenericParameters, PackageDeclaration, Param, StaticAccessorSig, TypeKind,
            TypeSymbol,
        };
        use crate::{
            FileId, ObjectField, Shape, Span, Visibility, mangle, type_size::TypeTooLarge,
        };

        let span = Span::at(FileId(0));
        let empty_class = TypeKind::Class {
            abstract_class: false,
            generics: GenericParameters::default(),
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
            static_accessors: Vec::new(),
            extends: None,
            implements: Vec::new(),
            doc: None,
        };
        let empty_json = serde_json::to_string(&empty_class).unwrap();
        assert!(
            !empty_json.contains("static_accessors"),
            "empty static_accessors should be omitted: {empty_json}"
        );
        assert_eq!(
            serde_json::from_str::<TypeKind>(&empty_json).unwrap(),
            empty_class
        );
        assert!(!empty_class.has_private_names());

        let box_mangled = mangle::package_symbol("@test/box", "Box");
        let getter_fn = mangle::extend(&mangle::static_member(&box_mangled, "size"), "<get>");
        let setter_fn = mangle::extend(&mangle::static_member(&box_mangled, "size"), "<set>");
        let private_fn = mangle::extend(&mangle::static_member(&box_mangled, "#secret"), "<get>");
        let meta_obj = Type::Object {
            fields: BTreeMap::from([(
                "count".into(),
                ObjectField {
                    ty: Type::Number,
                    optional: false,
                    readonly: false,
                    method: false,
                },
            )]),
            index: None,
            more_indexes: Vec::new(),
        };
        let with_static_accessors = TypeKind::Class {
            abstract_class: false,
            generics: GenericParameters::default(),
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
            static_accessors: vec![
                StaticAccessorSig {
                    accessor: AccessorSig::Getter {
                        name: "size".into(),
                        ret_ty: meta_obj.clone(),
                        private_name: false,
                        abstract_member: false,
                    },
                    function: getter_fn.clone(),
                    visibility: Visibility::Public,
                    inherited_from: None,
                    reads_this: false,
                    doc: crate::doc_comment::doc(FileId(0), "/** Current size. */"),
                },
                StaticAccessorSig {
                    accessor: AccessorSig::Setter {
                        name: "size".into(),
                        param: Param::new("next", Type::Array(Box::new(Type::String))),
                        private_name: false,
                        abstract_member: false,
                    },
                    function: setter_fn.clone(),
                    visibility: Visibility::Protected,
                    inherited_from: None,
                    reads_this: false,
                    doc: None,
                },
            ],
            extends: None,
            implements: Vec::new(),
            doc: None,
        };
        let json = serde_json::to_string(&with_static_accessors).unwrap();
        assert!(json.contains("static_accessors"), "{json}");
        assert_eq!(
            serde_json::from_str::<TypeKind>(&json).unwrap(),
            with_static_accessors
        );
        assert!(!with_static_accessors.has_private_names());

        let mut decl = PackageDeclaration::with_package("@test/box");
        decl.types.insert(
            "Box".into(),
            TypeSymbol {
                name: "Box".into(),
                mangled_name: mangle::package_symbol("@test/box", "Box"),
                declaration_span: span,
                kind: with_static_accessors,
                type_only: false,
            },
        );
        assert_eq!(decl.check_type_limits(), Ok(()));
        let shapes = decl.collect_shapes();
        assert!(
            shapes.contains(&Shape::from_type(&meta_obj).unwrap()),
            "expected getter return object shape in {shapes:?}"
        );
        assert!(
            shapes.contains(&Shape::Array(Box::new(Type::String))),
            "expected setter param array shape in {shapes:?}"
        );

        // A private-name static accessor alone flips `has_private_names`.
        let private_only = TypeKind::Class {
            abstract_class: false,
            generics: GenericParameters::default(),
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
            static_accessors: vec![StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "#secret".into(),
                    ret_ty: Type::Number,
                    private_name: true,
                    abstract_member: false,
                },
                function: private_fn,
                visibility: Visibility::Private,
                inherited_from: None,
                reads_this: false,
                doc: None,
            }],
            extends: None,
            implements: Vec::new(),
            doc: None,
        };
        assert!(private_only.has_private_names());

        // Oversized getter return type and oversized setter parameter type are rejected.
        let deep = (0..=crate::compiler_limits::MAX_TYPE_DEPTH)
            .fold(Type::Number, |inner, _| Type::Array(Box::new(inner)));
        for accessor in [
            AccessorSig::Getter {
                name: "deep".into(),
                ret_ty: deep.clone(),
                private_name: false,
                abstract_member: false,
            },
            AccessorSig::Setter {
                name: "deep".into(),
                param: Param::new("v", deep),
                private_name: false,
                abstract_member: false,
            },
        ] {
            let mut oversized_decl = PackageDeclaration::with_package("@test/deep");
            oversized_decl.types.insert(
                "Box".into(),
                TypeSymbol {
                    name: "Box".into(),
                    mangled_name: mangle::package_symbol("@test/deep", "Box"),
                    declaration_span: span,
                    kind: TypeKind::Class {
                        abstract_class: false,
                        generics: GenericParameters::default(),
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
                        static_accessors: vec![StaticAccessorSig {
                            accessor,
                            function: getter_fn.clone(),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        }],
                        extends: None,
                        implements: Vec::new(),
                        doc: None,
                    },
                    type_only: false,
                },
            );
            assert_eq!(oversized_decl.check_type_limits(), Err(TypeTooLarge::Depth));
        }
    }

    /// `ValueSymbol.type_only` omits itself when `false`, defaults to `false`
    /// on older serialized payloads, and round-trips when `true`.
    #[test]
    fn value_symbol_type_only_defaults_and_round_trips() {
        use super::{ValueKind, ValueSymbol};
        use crate::{FileId, Span, Type, mangle};

        let value = ValueSymbol {
            name: "limit".into(),
            mangled_name: mangle::package_symbol("@test/pkg", "limit"),
            declaration_span: Span::at(FileId(0)),
            kind: ValueKind::Const {
                ty: Type::Number,
                doc: None,
            },
            type_only: false,
        };
        let json = serde_json::to_string(&value).unwrap();
        assert!(!json.contains("type_only"), "{json}");
        assert_eq!(serde_json::from_str::<ValueSymbol>(&json).unwrap(), value);

        let type_only = ValueSymbol {
            type_only: true,
            ..value
        };
        let json = serde_json::to_string(&type_only).unwrap();
        assert!(json.contains(r#""type_only":true"#), "{json}");
        assert_eq!(
            serde_json::from_str::<ValueSymbol>(&json).unwrap(),
            type_only
        );
    }

    /// SUB-2644: `TypeSymbol.type_only` omits itself when `false`, defaults to
    /// `false` on older serialized payloads without the field, and round-trips
    /// when `true`.
    #[test]
    fn type_symbol_type_only_defaults_and_round_trips() {
        use std::collections::BTreeMap;

        use super::{GenericParameters, TypeKind, TypeSymbol};
        use crate::{FileId, Span, Visibility, mangle};

        let span = Span::at(FileId(0));
        let class_sym = TypeSymbol {
            name: "C".into(),
            mangled_name: mangle::package_symbol("@test/pkg", "C"),
            declaration_span: span,
            kind: TypeKind::Class {
                abstract_class: false,
                generics: GenericParameters::default(),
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
                static_accessors: Vec::new(),
                extends: None,
                implements: Vec::new(),
                doc: None,
            },
            type_only: false,
        };
        let num_enum_sym = TypeSymbol {
            name: "E".into(),
            mangled_name: mangle::package_symbol("@test/pkg", "E"),
            declaration_span: span,
            kind: TypeKind::NumberEnum {
                variants: vec![("A".into(), 0.0)],
                doc: None,
            },
            type_only: false,
        };
        let str_enum_sym = TypeSymbol {
            name: "S".into(),
            mangled_name: mangle::package_symbol("@test/pkg", "S"),
            declaration_span: span,
            kind: TypeKind::StringEnum {
                variants: vec![("A".into(), "a".into())],
                doc: None,
            },
            type_only: false,
        };

        for value_sym in [class_sym, num_enum_sym, str_enum_sym] {
            let plain_json = serde_json::to_string(&value_sym).unwrap();
            assert!(
                !plain_json.contains("type_only"),
                "false type_only should be omitted from JSON: {plain_json}"
            );
            assert_eq!(
                serde_json::from_str::<TypeSymbol>(&plain_json).unwrap(),
                value_sym
            );

            let type_only_sym = TypeSymbol {
                type_only: true,
                ..value_sym
            };
            let type_only_json = serde_json::to_string(&type_only_sym).unwrap();
            assert!(
                type_only_json.contains(r#""type_only":true"#),
                "true type_only should serialize: {type_only_json}"
            );
            assert_eq!(
                serde_json::from_str::<TypeSymbol>(&type_only_json).unwrap(),
                type_only_sym
            );
        }
    }
}
