//! Discovery + planning for recursive alias and data-interface validators.
//!
//! `x as T` lowers to a structural walk of `T`. When `T` is
//! recursive the walk would loop forever at codegen time, so recursive alias
//! and interface back-edges are compiled to *calls* into generated helpers.
//! Each helper validates the declaration's expanded shape or runtime interface
//! descriptor, and recursion terminates on the finite input value instead.
//!
//! This module finds every back-edge reachable from any runtime structural
//! check (casts and narrowed-field/interface guards),
//! records the expanded body each helper must emit, and collects the object
//! shapes those bodies need so the subtype/vtable pre-pass emits them even when
//! no literal of that shape appears in the program.

use std::collections::{BTreeMap, BTreeSet};

use crate::alias_bodies::AliasBodies;
use crate::codegen::dependency_usage::DependencyType;
use crate::type_size::{TypeLimits, TypeTooLarge};
use crate::typechecker::type_param_substitution::TypeParamSubstitution;
use crate::{
    MangledName, ObjectField, Shape, Type, TypeKind, TypedAst, TypedExprKind, TypedInterfaceMember,
    TypedTypeDecl,
};

/// Resolves a recursion back-edge to its body, for both `Type::AliasRef`
/// (→ alias body) and `Type::InterfaceRef` (→ structural object of a
/// **data-only** interface's properties). Imported declarations are keyed by
/// nominal identity; local declarations use their source names because the
/// typed declaration nodes do not retain their mangled identities.
pub struct ValidatorBodies {
    class_fields: BTreeMap<Type, Type>,
    aliases: AliasBodies,
    /// Interface identity → its flattened body. Method-bearing
    /// interfaces are omitted — they can't be constructed as plain objects, so
    /// the typechecker rejects them as JSON/cast targets before codegen.
    imported_interfaces: BTreeMap<MangledName, InterfaceBody>,
    local_interfaces: BTreeMap<String, InterfaceBody>,
    /// Codegen's allowance for expanding generic declarations.
    limits: TypeLimits,
}

/// What an interface declares or inherits, at its own type parameters.
struct InterfaceBody {
    generics: Vec<String>,
    fields: BTreeMap<String, ObjectField>,
    /// A declaration's index signatures include the inherited ones.
    index: Option<crate::IndexSignature>,
    more_indexes: Vec<crate::IndexSignature>,
    /// Whether the members say all that a value must be. They don't for an
    /// interface with a call or construct signature, for one of two interfaces
    /// of the same name, nor where the declaration leaves an inherited member
    /// out.
    is_plain_data: bool,
}

impl InterfaceBody {
    fn has_methods(&self) -> bool {
        self.fields.values().any(|field| field.method)
    }

    /// The object of the interface's members at the type arguments `args`.
    fn instantiated(&self, args: &[Type], limits: &TypeLimits) -> Result<Type, TypeTooLarge> {
        let object = Type::Object {
            fields: self.fields.clone(),
            index: self.index.clone(),
            more_indexes: self.more_indexes.clone(),
        };
        if self.generics.is_empty() {
            return Ok(object);
        }
        TypeParamSubstitution::instantiation(&self.generics, args).apply(&object, limits)
    }
}

impl ValidatorBodies {
    pub fn collect<'a>(
        ta: &TypedAst,
        dependency_types: impl IntoIterator<Item = &'a DependencyType<'a>>,
    ) -> Result<Self, TypeTooLarge> {
        let limits = TypeLimits::default();
        let mut aliases = AliasBodies::local(ta);
        let mut imported_interfaces = BTreeMap::new();
        for dependency_type in dependency_types {
            let sym = dependency_type.symbol;
            match &sym.kind {
                TypeKind::Alias { .. } => aliases.import(sym),
                TypeKind::Interface {
                    generics,
                    methods,
                    properties,
                    index,
                    more_indexes,
                    call,
                    construct,
                    ..
                } => {
                    imported_interfaces
                        .entry(sym.mangled_name.clone())
                        .or_insert_with(|| {
                            let mut fields: BTreeMap<String, ObjectField> = properties
                                .iter()
                                .map(|(field, sig)| {
                                    (
                                        field.clone(),
                                        ObjectField {
                                            ty: sig.ty.clone(),
                                            optional: sig.optional,
                                            readonly: sig.readonly,
                                            method: false,
                                        },
                                    )
                                })
                                .collect();
                            for name in methods.keys() {
                                fields.insert(name.clone(), inherited_method());
                            }
                            InterfaceBody {
                                generics: generics.to_vec(),
                                fields,
                                index: index.clone(),
                                more_indexes: more_indexes.clone(),
                                is_plain_data: call.is_none() && construct.is_none(),
                            }
                        });
                }
                _ => {}
            }
        }
        let mut pending = BTreeMap::new();
        // Two modules may each declare an interface of one name, and only the
        // last one is kept here.
        let mut ambiguous = BTreeSet::new();
        for decl in &ta.types {
            if let TypedTypeDecl::Interface(iface) = decl {
                let name = iface.name.name.clone();
                if pending.insert(name.clone(), iface).is_some() {
                    ambiguous.insert(name);
                }
            }
        }
        let mut local_interfaces = BTreeMap::new();
        // Resolve each declaration once, after its bases. Reusing flattened
        // contracts avoids exponential walks through diamond inheritance.
        while !pending.is_empty() {
            let mut ready = None;
            for (name, iface) in &pending {
                if !limits.spend_work(1) {
                    return Err(TypeTooLarge::Work);
                }
                let heritage = Heritage {
                    local: &local_interfaces,
                    imported: &imported_interfaces,
                    aliases: &aliases,
                    package: &ta.package_name,
                    limits: &limits,
                };
                if let Some(Inherited {
                    fields,
                    is_plain_data,
                }) = heritage.flattened(iface)?
                {
                    let names_every_property = iface
                        .property_names
                        .iter()
                        .all(|property| fields.contains_key(property));
                    let body = InterfaceBody {
                        generics: iface.generics.to_vec(),
                        fields,
                        index: iface.index.clone(),
                        more_indexes: iface.more_indexes.clone(),
                        is_plain_data: is_plain_data
                            && names_every_property
                            && !ambiguous.contains(name),
                    };
                    ready = Some((name.clone(), body));
                    break;
                }
            }
            let Some((name, body)) = ready else {
                // Source binding rejects cycles; public TypedAst callers may
                // still supply cyclic or unresolved heritage metadata.
                return Err(TypeTooLarge::Depth);
            };
            pending.remove(&name);
            local_interfaces.insert(name, body);
        }
        local_interfaces.retain(|_, body| !body.has_methods());
        imported_interfaces.retain(|_, body| !body.has_methods());
        Ok(Self {
            class_fields: ta.runtime_class_fields.clone(),
            aliases,
            imported_interfaces,
            local_interfaces,
            limits,
        })
    }

    /// Record any remaining imported type aliases from `dependencies` so
    /// codegen queries over pre-widening authored parameter types can still
    /// expand an imported `Type::AliasRef` whose lowered parameter became
    /// `Type::Unknown`.
    pub fn register_imported_aliases(&mut self, dependencies: &[&crate::PackageDeclaration]) {
        for package in dependencies {
            self.aliases.import_package(package);
        }
    }

    /// The body a bare alias reference stands for; see [`AliasBodies::resolve`].
    pub(crate) fn resolve_alias(&self, ty: &Type) -> Result<Option<Type>, TypeTooLarge> {
        self.aliases.resolve(ty, &self.limits)
    }

    /// One helper per generic declaration, with its arguments supplied as predicates.
    pub fn generic_key(&self, ty: &Type) -> Option<Type> {
        let generics = match ty.peel() {
            Type::AliasRef { mangled, name, .. } => self.aliases.generics(mangled, name)?,
            Type::InterfaceRef { mangled, name, .. } => self
                .imported_interfaces
                .get(mangled)
                .or_else(|| self.local_interfaces.get(name))?
                .generics
                .as_slice(),
            _ => return None,
        };
        if generics.is_empty() {
            return None;
        }
        let arguments = generics.iter().cloned().map(Type::TypeVar).collect();
        let key = match ty.peel() {
            Type::AliasRef {
                package,
                mangled,
                name,
                ..
            } => Type::AliasRef {
                package: package.clone(),
                mangled: mangled.clone(),
                name: name.clone(),
                args: arguments,
            },
            Type::InterfaceRef {
                package,
                mangled,
                name,
                ..
            } => Type::InterfaceRef {
                package: package.clone(),
                mangled: mangled.clone(),
                name: name.clone(),
                args: arguments,
            },
            _ => return None,
        };
        Some(key)
    }

    /// Expand one level: a `Type::AliasRef` becomes its alias body, a
    /// `Type::InterfaceRef` becomes its data-only property shape (both peeled,
    /// with generic args substituted); any other type returns `ty.peel()` cloned.
    /// Fails when substituting the arguments passes a type limit.
    pub fn expand_one(&self, ty: &Type) -> Result<Type, TypeTooLarge> {
        self.expand_one_within(ty, &self.limits)
    }

    /// [`Self::expand_one`] drawing on `limits`, for a search that may fail:
    /// it must not use up the allowance the validators need.
    fn expand_one_within(&self, ty: &Type, limits: &TypeLimits) -> Result<Type, TypeTooLarge> {
        Ok(match ty.peel() {
            Type::ClassRef { .. } => self
                .class_fields
                .get(ty.peel())
                .cloned()
                .unwrap_or_else(|| ty.peel().clone()),
            Type::AliasRef { .. } => self
                .aliases
                .body(ty, limits)?
                .unwrap_or_else(|| ty.peel().clone()),
            Type::InterfaceRef { args, .. } => match self.interface_body(ty) {
                Some(body) => body.instantiated(args, limits)?,
                None => ty.peel().clone(),
            },
            other => other.clone(),
        })
    }

    /// The body of an alias or an interface, or `None` where the declaration
    /// doesn't say all that a value of `ty` must be.
    pub(super) fn plain_data_body(&self, ty: &Type, limits: &TypeLimits) -> Option<Type> {
        let is_alias = matches!(ty.peel(), Type::AliasRef { .. });
        if !is_alias && !self.interface_body(ty)?.is_plain_data {
            return None;
        }
        self.expand_one_within(ty, limits).ok()
    }

    fn interface_body(&self, ty: &Type) -> Option<&InterfaceBody> {
        let Type::InterfaceRef { mangled, name, .. } = ty.peel() else {
            return None;
        };
        self.imported_interfaces
            .get(mangled)
            .or_else(|| self.local_interfaces.get(name))
    }
}

/// What an interface has from its bases and its own members.
struct Inherited {
    fields: BTreeMap<String, ObjectField>,
    /// See [`InterfaceBody::is_plain_data`].
    is_plain_data: bool,
}

/// Expands only heritage edges, against already flattened contracts. Property
/// types stay nominal so recursive fields remain validator back-edges.
struct Heritage<'a> {
    local: &'a BTreeMap<String, InterfaceBody>,
    imported: &'a BTreeMap<MangledName, InterfaceBody>,
    aliases: &'a AliasBodies,
    package: &'a str,
    limits: &'a TypeLimits,
}

impl Heritage<'_> {
    fn contract(
        &self,
        owner: &crate::Package,
        mangled: &MangledName,
        name: &str,
    ) -> Option<&InterfaceBody> {
        self.imported.get(mangled).or_else(|| {
            (owner.as_str() == self.package)
                .then(|| self.local.get(name))
                .flatten()
        })
    }

    /// `None` while a base is not flattened yet, and for a base that never is:
    /// an alias without a body, or a type an interface can't extend.
    fn flattened(
        &self,
        iface: &crate::TypedInterfaceDecl,
    ) -> Result<Option<Inherited>, TypeTooLarge> {
        let mut fields = BTreeMap::new();
        let mut is_plain_data = true;
        let mut budget = self.limits.budget();
        for base in &iface.extends {
            let Some(inherited) = self.base(base, &mut budget, 1)? else {
                return Ok(None);
            };
            fields.extend(inherited.fields);
            is_plain_data &= inherited.is_plain_data;
        }
        // Keep method markers until all overrides have been applied. A derived
        // property can replace an inherited method (and vice versa).
        for member in &iface.members {
            budget.charge(1)?;
            if let TypedInterfaceMember::Property { ty, .. } = member {
                budget.charge_copy(ty, 2)?;
            }
            let (name, field) = match member {
                // A signature is no field of the shape.
                TypedInterfaceMember::CallSignature { .. }
                | TypedInterfaceMember::ConstructSignature { .. } => {
                    is_plain_data = false;
                    continue;
                }
                TypedInterfaceMember::Method { name, .. } => (name, inherited_method()),
                TypedInterfaceMember::Property {
                    name,
                    ty,
                    optional,
                    readonly,
                    ..
                } => (
                    name,
                    ObjectField {
                        ty: ty.clone(),
                        optional: *optional,
                        readonly: *readonly,
                        method: false,
                    },
                ),
            };
            fields.insert(name.name.clone(), field);
        }
        crate::type_size::check(&Type::Object {
            fields: fields.clone(),
            index: None,
            more_indexes: Vec::new(),
        })?;
        Ok(Some(Inherited {
            fields,
            is_plain_data,
        }))
    }

    /// References to interfaces use cached contracts, so recursion here follows
    /// alias bodies and intersections, never the inheritance graph.
    fn base(
        &self,
        ty: &Type,
        budget: &mut crate::type_size::TypeBudget<'_>,
        depth: u32,
    ) -> Result<Option<Inherited>, TypeTooLarge> {
        budget.charge_copy(ty, depth)?;
        match ty.peel() {
            // Call signatures have no data fields for structural validation.
            Type::Function { .. } => Ok(Some(Inherited {
                fields: BTreeMap::new(),
                is_plain_data: false,
            })),
            Type::Object { fields, .. } => Ok(Some(Inherited {
                fields: fields.clone(),
                is_plain_data: true,
            })),
            Type::ClassRef { .. } | Type::Array(_) | Type::Tuple(_) | Type::Uint8Array => {
                Ok(Some(Inherited {
                    fields: BTreeMap::from([(
                        BUILT_IN_OR_CLASS_BASE.to_owned(),
                        inherited_method(),
                    )]),
                    is_plain_data: false,
                }))
            }
            Type::AliasRef { .. } => {
                let Some(body) = self.aliases.resolve(ty, self.limits)? else {
                    return Ok(None);
                };
                self.base(&body, budget, depth + 1)
            }
            Type::InterfaceRef {
                package: owner,
                mangled,
                name,
                args,
            } => {
                let Some(contract) = self.contract(owner, mangled, name) else {
                    return Ok(None);
                };
                let body = contract.instantiated(args, self.limits)?;
                let inherited = self.base(&body, budget, depth + 1)?;
                Ok(inherited.map(|inherited| Inherited {
                    is_plain_data: contract.is_plain_data,
                    ..inherited
                }))
            }
            Type::Intersection(bases) => {
                let mut fields = BTreeMap::new();
                let mut is_plain_data = true;
                for base in bases {
                    let Some(other) = self.base(base, budget, depth + 1)? else {
                        return Ok(None);
                    };
                    intersect_fields(&mut fields, other.fields, budget, depth + 1)?;
                    is_plain_data &= other.is_plain_data;
                }
                Ok(Some(Inherited {
                    fields,
                    is_plain_data,
                }))
            }
            _ => Ok(None),
        }
    }
}

/// The method marker of an interface that extends a class or an array. A value
/// of it is no plain object, whatever members the interface declares over the
/// base's. The `\0` keeps it apart from the names those members have.
const BUILT_IN_OR_CLASS_BASE: &str = "\0base";

fn intersect_fields(
    fields: &mut BTreeMap<String, ObjectField>,
    other: BTreeMap<String, ObjectField>,
    budget: &mut crate::type_size::TypeBudget<'_>,
    depth: u32,
) -> Result<(), TypeTooLarge> {
    for (name, field) in other {
        if let Some(existing) = fields.get_mut(&name) {
            existing.ty = intersect_field_types(&existing.ty, &field.ty, budget, depth)?;
            existing.optional &= field.optional;
            existing.readonly &= field.readonly;
            existing.method |= field.method;
        } else {
            fields.insert(name, field);
        }
    }
    Ok(())
}

/// Meet the concrete data shapes carried by raw external heritage metadata.
/// Named recursive properties stay finite references; equal ones deduplicate.
fn intersect_field_types(
    left: &Type,
    right: &Type,
    budget: &mut crate::type_size::TypeBudget<'_>,
    depth: u32,
) -> Result<Type, TypeTooLarge> {
    budget.charge_copy(left, depth)?;
    budget.charge_copy(right, depth)?;
    if let Type::Union(members) = left.peel() {
        return members
            .iter()
            .map(|member| intersect_field_types(member, right, budget, depth + 1))
            .collect::<Result<Vec<_>, _>>()
            .map(Type::union);
    }
    if let Type::Union(members) = right.peel() {
        return members
            .iter()
            .map(|member| intersect_field_types(left, member, budget, depth + 1))
            .collect::<Result<Vec<_>, _>>()
            .map(Type::union);
    }
    if let (
        Type::Object {
            fields: left,
            index: None,
            ..
        },
        Type::Object {
            fields: right,
            index: None,
            ..
        },
    ) = (left.peel(), right.peel())
    {
        let mut fields = left.clone();
        intersect_fields(&mut fields, right.clone(), budget, depth + 1)?;
        return Ok(Type::Object {
            fields,
            index: None,
            more_indexes: Vec::new(),
        });
    }
    Ok(Type::intersection(vec![left.clone(), right.clone()]))
}

/// Method types are irrelevant to data validation; the marker keeps override
/// precedence without copying signatures that cannot be checked as plain data.
fn inherited_method() -> ObjectField {
    ObjectField {
        ty: Type::Unknown,
        optional: false,
        readonly: false,
        method: true,
    }
}

/// One generated validator: the back-edge it keys on and the expanded body its
/// function emits. `func_idx`/`type_idx` are filled in during index allocation.
#[derive(Clone, Debug)]
pub struct ValidatorPlan {
    pub key: Type,
    pub body: Type,
    pub rejects_polymorphic_edge: bool,
}

/// Generated runtime validators and the extra object shapes their bodies need.
pub struct RecursiveValidators {
    pub plans: Vec<ValidatorPlan>,
    pub extra_shapes: Vec<Shape>,
    /// The property names of the shapes no value can have, which their tests
    /// still read.
    pub extra_field_names: Vec<String>,
    pub descriptor_types: BTreeSet<Type>,
}

pub fn discover<'a>(
    ta: &TypedAst,
    dependency_types: impl IntoIterator<Item = &'a DependencyType<'a>>,
    bodies: &ValidatorBodies,
) -> Result<RecursiveValidators, crate::compiler_error::CompilerFailure> {
    let mut discovery = Discovery::new(bodies);
    discovery.scan_expressions(ta)?;
    discovery.scan_type_arguments(ta)?;
    discovery.scan_runtime_tests(ta)?;
    discovery.scan_local_class_fields(ta)?;
    discovery.scan_dependency_class_fields(dependency_types)?;
    discovery.finish()
}

struct Discovery<'a> {
    bodies: &'a ValidatorBodies,
    shapes: BTreeSet<Shape>,
    plain_objects: BTreeSet<Type>,
    expanded_keys: BTreeSet<Type>,
    rejected_keys: BTreeSet<Type>,
    descriptor_types: BTreeSet<Type>,
}

impl<'a> Discovery<'a> {
    fn new(bodies: &'a ValidatorBodies) -> Self {
        Self {
            bodies,
            shapes: BTreeSet::new(),
            plain_objects: BTreeSet::new(),
            expanded_keys: BTreeSet::new(),
            rejected_keys: BTreeSet::new(),
            descriptor_types: BTreeSet::new(),
        }
    }

    fn walk(&mut self, ty: &Type) -> Result<(), crate::compiler_error::CompilerFailure> {
        collect_descriptor_arguments(ty, &mut self.descriptor_types);
        Traversal::new(
            self.bodies,
            &mut self.expanded_keys,
            &mut self.rejected_keys,
            &mut self.shapes,
            &mut self.plain_objects,
        )
        .walk(ty)?;
        Ok(())
    }

    fn scan_expressions(
        &mut self,
        ta: &TypedAst,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for i in ta.expr_ids().map_err(crate::codegen::arena_failure)? {
            let expr = ta.try_expr(i).map_err(crate::codegen::arena_failure)?;
            match &expr.kind {
                TypedExprKind::Cast {
                    check: Some(shape), ..
                } => {
                    self.walk(shape)?;
                }
                TypedExprKind::MethodCall {
                    receiver,
                    iface,
                    member,
                    ..
                }
                | TypedExprKind::GenericMethodCall {
                    receiver,
                    iface,
                    member,
                    ..
                } => {
                    let receiver_ty = ta
                        .source_type(*receiver)
                        .map_err(crate::codegen::arena_failure)?;
                    let authored_ret = ta.source_type(i).map_err(crate::codegen::arena_failure)?;
                    if let Some(checked) =
                        crate::codegen::function_emitter::expr::predicate_return_check_shape(
                            iface,
                            member.key(),
                            receiver_ty,
                            authored_ret,
                        )
                    {
                        self.walk(&checked)?;
                    }
                }
                TypedExprKind::OptionalChain { base, parts } => {
                    let source_types = ta.runtime_chain_types.get(&i);
                    let mut receiver_ty = match source_types.and_then(|types| types.first()) {
                        Some(ty) => ty,
                        None => ta
                            .source_type(*base)
                            .map_err(crate::codegen::arena_failure)?,
                    };
                    for (index, part) in parts.iter().enumerate() {
                        let authored_ret = source_types
                            .and_then(|types| types.get(index + 1))
                            .unwrap_or_else(|| part.result_ty());
                        if let crate::TypedChainPart::MethodCall { iface, member, .. } = part
                            && let Some(checked) =
                                crate::codegen::function_emitter::expr::predicate_return_check_shape(
                                    iface,
                                    member.key(),
                                    receiver_ty,
                                    authored_ret,
                                )
                        {
                            self.walk(&checked)?;
                        }
                        receiver_ty = authored_ret;
                    }
                }
                _ => {}
            }
        }
        if let Some(argument) = &ta.finalizer_argument {
            self.walk(&argument.check)?;
        }
        if let Some(plan) = &ta.function_invoke {
            for argument in &plan.arguments {
                if let crate::FunctionArgumentCheck::Checked(check) = argument {
                    self.walk(&check.check)?;
                }
            }
        }
        Ok(())
    }

    /// Walks the type arguments `runtime_descriptors::allocate` makes
    /// descriptors for, which must stay the same ones: a descriptor's predicate
    /// tests its whole type, even where nothing else in the module does.
    fn scan_type_arguments(
        &mut self,
        ta: &TypedAst,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for ty in super::runtime_descriptors::passed_type_arguments(ta)?
            .into_iter()
            .flatten()
        {
            self.walk(ty)?;
        }
        for context in ta.runtime_class_contexts.values().flatten() {
            for ty in &context.args {
                self.walk(ty)?;
            }
        }
        for ty in &super::runtime_descriptors::main_type_arguments(ta) {
            self.walk(ty)?;
        }
        Ok(())
    }

    fn scan_runtime_tests(
        &mut self,
        ta: &TypedAst,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for (key, test) in &ta.runtime_type_tests {
            match test {
                crate::FieldNarrowingTest::Shape(shape) => self.walk(shape)?,
                crate::FieldNarrowingTest::Interface(interface) => {
                    for index in
                        crate::stored_index_signatures(&interface.index, &interface.more_indexes)
                    {
                        self.walk(&index.value)?;
                    }
                    for member in interface.members.values() {
                        self.walk(&member.ty)?;
                    }
                    if is_generic_interface_key(key)
                        || interface_test_is_recursive(ta, key, interface)
                    {
                        self.expanded_keys.insert(key.clone());
                    }
                    self.scan_interface_carriers(interface)?;
                }
                crate::FieldNarrowingTest::NonNull
                | crate::FieldNarrowingTest::Substituted
                | crate::FieldNarrowingTest::Representation => {}
            }
        }
        Ok(())
    }

    fn scan_interface_carriers(
        &mut self,
        interface: &crate::InterfaceNarrowingTest,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for carrier in &interface.non_shape_carriers {
            match carrier {
                crate::InterfaceCarrier::Array(ty)
                | crate::InterfaceCarrier::Function(ty)
                | crate::InterfaceCarrier::Set(ty) => {
                    self.walk(ty)?;
                }
                crate::InterfaceCarrier::Map(key, value) => {
                    self.walk(key)?;
                    self.walk(value)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn scan_local_class_fields(
        &mut self,
        ta: &TypedAst,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for decl in &ta.types {
            let TypedTypeDecl::Class(class) = decl else {
                continue;
            };
            for check in class
                .fields
                .iter()
                .filter_map(|field| field.narrowing_check.as_deref())
            {
                if let crate::FieldNarrowingTest::Shape(shape) = &check.test {
                    self.walk(shape)?;
                }
            }
        }
        Ok(())
    }

    fn scan_dependency_class_fields<'b>(
        &mut self,
        dependency_types: impl IntoIterator<Item = &'b DependencyType<'b>>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        for dependency_type in dependency_types {
            let TypeKind::Class {
                narrowing_checks, ..
            } = &dependency_type.symbol.kind
            else {
                continue;
            };
            for check in narrowing_checks.values() {
                if let crate::FieldNarrowingTest::Shape(shape) = &check.test {
                    self.walk(shape)?;
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<RecursiveValidators, crate::compiler_error::CompilerFailure> {
        let mut all_keys = self.expanded_keys.clone();
        all_keys.extend(self.rejected_keys.iter().cloned());
        let plans: Vec<_> = all_keys
            .into_iter()
            .map(|key| {
                let rejects_polymorphic_edge =
                    self.rejected_keys.contains(&key) && !self.expanded_keys.contains(&key);
                let body = expanded(self.bodies, &key)?;
                Ok(ValidatorPlan {
                    key,
                    body,
                    rejects_polymorphic_edge,
                })
            })
            .collect::<Result<_, crate::compiler_error::CompilerFailure>>()?;
        let mut descriptor_types = self.descriptor_types;
        for plan in &plans {
            // Generic validators store their environment in a predicate closure
            // whose function is the unknown descriptor, even without source calls.
            if !plan.rejects_polymorphic_edge
                && !super::runtime_descriptors::parameters(&plan.key).is_empty()
            {
                descriptor_types.insert(Type::Unknown);
            }
            collect_descriptor_arguments(&plan.body, &mut descriptor_types);
        }
        for shape in &self.shapes {
            if let Shape::Object {
                fields,
                index,
                more_indexes,
            } = shape
            {
                for index in crate::stored_index_signatures(index, more_indexes) {
                    collect_descriptor_arguments(&index.value, &mut descriptor_types);
                }
                for field in fields.values() {
                    collect_descriptor_arguments(&field.ty, &mut descriptor_types);
                }
            }
        }
        // No value has a property of type `<error>`, so a shape with one needs no
        // type, equality or hashing. A type argument can still name it: the arena
        // keeps calls that inference tried and discarded, and `Required` gives a
        // property that can only be `undefined` that type.
        let (impossible, extra_shapes): (Vec<Shape>, Vec<Shape>) =
            self.shapes.into_iter().partition(has_error_property);
        Ok(RecursiveValidators {
            descriptor_types,
            plans,
            extra_shapes,
            extra_field_names: impossible.iter().flat_map(property_names).collect(),
        })
    }
}

fn has_error_property(shape: &Shape) -> bool {
    matches!(shape, Shape::Object { fields, .. }
        if fields.values().any(|field| matches!(field.ty.peel(), Type::Error)))
}

fn property_names(shape: &Shape) -> Vec<String> {
    match shape {
        Shape::Object { fields, .. } => fields.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

fn interface_test_is_recursive(
    ta: &TypedAst,
    key: &Type,
    interface: &crate::InterfaceNarrowingTest,
) -> bool {
    let mut visited = BTreeSet::from([key.clone()]);
    crate::stored_index_signatures(&interface.index, &interface.more_indexes)
        .any(|index| type_reaches_interface(&index.value, key.peel(), ta, &mut visited))
        || interface
            .members
            .values()
            .any(|member| type_reaches_interface(&member.ty, key.peel(), ta, &mut visited))
}

fn type_reaches_interface(
    ty: &Type,
    target: &Type,
    ta: &TypedAst,
    visited: &mut BTreeSet<Type>,
) -> bool {
    let ty = ty.peel();
    if ty == target {
        return true;
    }
    match ty {
        Type::Array(element) => type_reaches_interface(element, target, ta, visited),
        Type::Tuple(tuple) => tuple
            .all_types()
            .any(|element| type_reaches_interface(element, target, ta, visited)),
        Type::Union(elements) => elements
            .iter()
            .any(|element| type_reaches_interface(element, target, ta, visited)),
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            crate::stored_index_signatures(index, more_indexes)
                .any(|i| type_reaches_interface(&i.value, target, ta, visited))
                || fields
                    .values()
                    .any(|field| type_reaches_interface(&field.ty, target, ta, visited))
        }
        Type::Function { params, ret, .. } => {
            params
                .iter()
                .any(|param| type_reaches_interface(param, target, ta, visited))
                || type_reaches_interface(ret, target, ta, visited)
        }
        Type::InterfaceRef { args, .. } => {
            if args
                .iter()
                .any(|arg| type_reaches_interface(arg, target, ta, visited))
            {
                return true;
            }
            // An interface stays visited after its walk: reachability of the
            // one target does not depend on the path, and exploring a shared
            // interface again from each member that references it is
            // exponential in the nesting.
            if !visited.insert(ty.clone()) {
                return false;
            }
            match ta.runtime_type_tests.get(ty) {
                Some(crate::FieldNarrowingTest::Interface(test)) => test
                    .members
                    .values()
                    .any(|member| type_reaches_interface(&member.ty, target, ta, visited)),
                _ => false,
            }
        }
        Type::ClassRef { args, .. } | Type::AliasRef { args, .. } => args
            .iter()
            .any(|arg| type_reaches_interface(arg, target, ta, visited)),
        _ => false,
    }
}

/// Per-root traversal state. Exact instantiations and active declaration
/// identities are distinct: regular recursion reuses a validator, while a
/// type-growing polymorphic edge gets a rejecting helper.
struct Traversal<'a, 'b> {
    bodies: &'a ValidatorBodies,
    validators: &'b mut BTreeSet<Type>,
    rejected: &'b mut BTreeSet<Type>,
    shapes: &'b mut BTreeSet<Shape>,
    /// Object types already walked, across roots, that reference no alias,
    /// interface or class: recording their shapes is the walk's only effect, so
    /// they need no second walk. Walking a deep object again for every runtime
    /// test that contains it is quadratic in its depth.
    plain_objects: &'b mut BTreeSet<Type>,
    active_declarations: BTreeSet<MangledName>,
    seen_instantiations: BTreeSet<Type>,
    /// References whose arguments were walked. The body of one may refer to
    /// its arguments, so walking them each time is exponential in the nesting.
    walked_arguments: BTreeSet<Type>,
}

impl<'a, 'b> Traversal<'a, 'b> {
    fn new(
        bodies: &'a ValidatorBodies,
        validators: &'b mut BTreeSet<Type>,
        rejected: &'b mut BTreeSet<Type>,
        shapes: &'b mut BTreeSet<Shape>,
        plain_objects: &'b mut BTreeSet<Type>,
    ) -> Self {
        Self {
            bodies,
            validators,
            rejected,
            shapes,
            plain_objects,
            active_declarations: BTreeSet::new(),
            seen_instantiations: BTreeSet::new(),
            walked_arguments: BTreeSet::new(),
        }
    }

    /// Walks `ty`, reporting whether it reached an alias, interface or class
    /// reference, whose handling depends on this root's traversal state.
    fn walk(&mut self, ty: &Type) -> Result<bool, crate::compiler_error::CompilerFailure> {
        let peeled = ty.peel();
        Ok(match peeled {
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                if self.plain_objects.contains(peeled) {
                    return Ok(false);
                }
                let mut references = false;
                for index in crate::stored_index_signatures(index, more_indexes) {
                    references |= self.walk(&index.value)?;
                }
                self.shapes.insert(Shape::Object {
                    more_indexes: more_indexes.clone(),
                    index: index.clone(),
                    fields: fields.clone(),
                });
                for field in fields.values() {
                    references |= self.walk(&field.ty)?;
                }
                if !references {
                    self.plain_objects.insert(peeled.clone());
                }
                references
            }
            Type::Array(element) => self.walk(element)?,
            Type::Tuple(tuple) => {
                let mut references = false;
                for element in tuple.all_types() {
                    references |= self.walk(element)?;
                }
                references
            }
            Type::Union(elements) | Type::Intersection(elements) => {
                let mut references = false;
                for element in elements {
                    references |= self.walk(element)?;
                }
                references
            }
            Type::Function { params, ret, .. } => {
                let mut references = false;
                for param in params {
                    references |= self.walk(param)?;
                }
                references | self.walk(ret)?
            }
            Type::AliasRef { mangled, args, .. } => {
                if expanded(self.bodies, peeled)? != *peeled {
                    self.walk_alias(peeled, mangled)?;
                }
                self.walk_arguments(peeled, args)?;
                true
            }
            Type::ClassRef { mangled, args, .. } => {
                // Arguments first: a class has no generic validator, so a
                // `Box<number>` met first inside `Box<Box<number>>` is rejected.
                self.walk_arguments(peeled, args)?;
                if expanded(self.bodies, peeled)? != *peeled {
                    self.walk_interface(peeled, mangled)?;
                }
                true
            }
            Type::InterfaceRef { mangled, args, .. } => {
                if expanded(self.bodies, peeled)? != *peeled {
                    self.walk_interface(peeled, mangled)?;
                }
                self.walk_arguments(peeled, args)?;
                true
            }
            _ => false,
        })
    }

    /// Walks the arguments of the reference `ty`. Each has a descriptor of its
    /// own (`collect_descriptor_arguments`), even one the declaration's body
    /// doesn't use.
    fn walk_arguments(
        &mut self,
        ty: &Type,
        args: &[Type],
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.walked_arguments.insert(ty.clone()) {
            for arg in args {
                self.walk(arg)?;
            }
        }
        Ok(())
    }

    fn walk_alias(
        &mut self,
        ty: &Type,
        identity: &MangledName,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if !self.seen_instantiations.insert(ty.clone()) {
            return Ok(());
        }
        self.walk_expanded_reference(ty, identity)?;
        Ok(())
    }

    fn walk_interface(
        &mut self,
        ty: &Type,
        identity: &MangledName,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if !self.seen_instantiations.insert(ty.clone()) {
            if self.active_declarations.contains(identity) {
                self.validators.insert(ty.clone());
            }
            return Ok(());
        }
        self.walk_expanded_reference(ty, identity)?;
        Ok(())
    }

    fn walk_expanded_reference(
        &mut self,
        ty: &Type,
        identity: &MangledName,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if !self.active_declarations.insert(identity.clone()) {
            if let Some(key) = self.bodies.generic_key(ty) {
                if self.validators.insert(key.clone()) {
                    let body = expanded(self.bodies, &key)?;
                    self.walk(&body)?;
                }
            } else {
                self.rejected.insert(ty.clone());
            }
            return Ok(());
        }
        self.validators.insert(ty.clone());
        let body = expanded(self.bodies, ty)?;
        self.walk(&body)?;
        self.active_declarations.remove(identity);
        Ok(())
    }
}

/// [`ValidatorBodies::expand_one`], with a type limit as a codegen failure.
fn expanded(
    bodies: &ValidatorBodies,
    ty: &Type,
) -> Result<Type, crate::compiler_error::CompilerFailure> {
    bodies.expand_one(ty).map_err(|exceeded| {
        exceeded.into_failure(crate::compiler_error::CompilerStage::Codegen, None)
    })
}

fn collect_descriptor_arguments(ty: &Type, out: &mut BTreeSet<Type>) {
    match ty.peel() {
        Type::AliasRef { args, .. }
        | Type::InterfaceRef { args, .. }
        | Type::ClassRef { args, .. } => {
            for arg in args {
                out.insert(arg.clone());
                collect_descriptor_arguments(arg, out);
            }
        }
        Type::Array(ty) => collect_descriptor_arguments(ty, out),
        Type::Tuple(tuple) => {
            for ty in tuple.all_types() {
                collect_descriptor_arguments(ty, out);
            }
        }
        Type::Union(types) | Type::Intersection(types) => {
            for ty in types {
                collect_descriptor_arguments(ty, out);
            }
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            for i in crate::stored_index_signatures(index, more_indexes) {
                collect_descriptor_arguments(&i.value, out);
            }
            for field in fields.values() {
                collect_descriptor_arguments(&field.ty, out);
            }
        }
        _ => {}
    }
}

fn is_generic_interface_key(ty: &Type) -> bool {
    let Type::InterfaceRef { args, .. } = ty else {
        return false;
    };
    if args.is_empty() {
        return false;
    }
    let mut seen = BTreeSet::new();
    args.iter()
        .all(|arg| matches!(arg, Type::TypeVar(name) if seen.insert(name.as_str())))
}

#[cfg(test)]
mod inheritance_tests {
    use super::*;

    fn reference(name: &str, args: Vec<Type>) -> Type {
        Type::interface_ref(
            crate::Package("main".into()),
            name,
            crate::mangle::package_symbol("main", name),
            args,
        )
    }

    fn declaration(name: &str, extends: Vec<Type>, ty: Type) -> crate::TypedInterfaceDecl {
        crate::TypedInterfaceDecl {
            name: crate::Ident {
                name: name.into(),
                span: crate::Span::at(crate::FileId(0)),
            },
            generics: crate::GenericParameters::unconstrained(vec!["T".into()]),
            extends,
            members: vec![TypedInterfaceMember::Property {
                name: crate::Ident {
                    name: "value".into(),
                    span: crate::Span::at(crate::FileId(0)),
                },
                ty,
                optional: false,
                readonly: false,
                doc: None,
            }],
            property_names: BTreeSet::from(["value".into()]),
            index: None,
            more_indexes: Vec::new(),
            doc: None,
        }
    }

    #[test]
    fn inherited_validator_fields_substitute_generics_and_keep_own_overrides() {
        let mut base = declaration("Base", vec![], Type::TypeVar("T".into()));
        if let TypedInterfaceMember::Property {
            name,
            optional,
            readonly,
            ..
        } = &mut base.members[0]
        {
            name.name = "inherited".into();
            *optional = true;
            *readonly = true;
        }
        let intermediate = declaration(
            "Intermediate",
            vec![reference("Base", vec![Type::TypeVar("T".into())])],
            Type::String,
        );
        let derived = declaration(
            "Derived",
            vec![reference("Intermediate", vec![Type::TypeVar("T".into())])],
            Type::Number,
        );
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types = vec![
            TypedTypeDecl::Interface(derived),
            TypedTypeDecl::Interface(base),
            TypedTypeDecl::Interface(intermediate),
        ];
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("Derived", vec![Type::Boolean]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(fields["value"].ty, Type::Number);
        assert_eq!(fields["inherited"].ty, Type::Boolean);
        assert!(fields["inherited"].optional && fields["inherited"].readonly);
    }

    /// No schema may be built from a declaration that says less than a value
    /// must be: one of two interfaces of a name, one whose class base the
    /// front end left out, and one that inherits from such an interface.
    #[test]
    fn an_incomplete_declaration_is_no_plain_data() {
        let interface =
            |name: &str, bases| TypedTypeDecl::Interface(declaration(name, bases, Type::Number));
        let mut partial = declaration("Partial", vec![], Type::Number);
        partial.property_names.insert("inherited".into());
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types = vec![
            interface("Whole", vec![]),
            interface("Twice", vec![]),
            interface("Twice", vec![]),
            TypedTypeDecl::Interface(partial),
            interface("Derived", vec![reference("Partial", vec![Type::Number])]),
        ];
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let body = |name| {
            bodies.plain_data_body(&reference(name, vec![Type::Number]), &TypeLimits::default())
        };
        assert!(body("Whole").is_some());
        for name in ["Twice", "Partial", "Derived", "Unknown"] {
            assert_eq!(body(name), None, "{name}");
        }
    }

    #[test]
    fn an_expanded_interface_keeps_its_index_signature() {
        let mut counts = declaration("Counts", vec![], Type::Number);
        counts.index = Some(crate::IndexSignature {
            string_keyof_includes_number: true,
            key: Box::new(Type::String),
            value: Box::new(Type::TypeVar("T".into())),
            readonly: false,
        });
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types = vec![TypedTypeDecl::Interface(counts)];
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { index, .. } = bodies
            .expand_one(&reference("Counts", vec![Type::Number]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(*index.expect("the index signature").value, Type::Number);
    }

    #[test]
    fn inherited_validator_fields_preserve_recursive_property_edges() {
        let base = declaration(
            "Base",
            vec![],
            Type::union(vec![
                Type::Null,
                reference("Derived", vec![Type::TypeVar("T".into())]),
            ]),
        );
        let mut derived = declaration(
            "Derived",
            vec![reference("Base", vec![Type::TypeVar("T".into())])],
            Type::Number,
        );
        derived.members.clear();
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types = vec![
            TypedTypeDecl::Interface(base),
            TypedTypeDecl::Interface(derived),
        ];
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("Derived", vec![Type::String]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(
            fields["value"].ty,
            Type::union(vec![Type::Null, reference("Derived", vec![Type::String])])
        );
    }

    #[test]
    fn diamond_heritage_reuses_flattened_contracts() {
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        for i in 0usize..30 {
            let bases = (i.saturating_sub(2)..i)
                .map(|base| reference(&format!("I{base}"), vec![Type::Number]))
                .collect();
            let mut decl = declaration(&format!("I{i}"), bases, Type::Number);
            if i > 0 {
                decl.members.clear();
            }
            ast.types.push(TypedTypeDecl::Interface(decl));
        }
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("I29", vec![Type::Number]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(fields["value"].ty, Type::Number);
    }

    #[test]
    fn property_override_removes_inherited_method_marker() {
        let mut base = declaration("Base", vec![], Type::Number);
        base.members = vec![TypedInterfaceMember::Method {
            name: crate::Ident {
                name: "value".into(),
                span: crate::Span::at(crate::FileId(0)),
            },
            generics: Default::default(),
            params: vec![],
            return_type: Type::Number,
            doc: None,
        }];
        let function = Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(Type::Number),
            has_rest: false,
            optional: 0,
            predicate: None,
        };
        let derived = declaration(
            "Derived",
            vec![reference("Base", vec![Type::Number])],
            function.clone(),
        );
        let mut method_child = declaration(
            "Methods",
            vec![reference("Base", vec![Type::Number])],
            Type::Number,
        );
        method_child.members.clear();
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types = vec![
            TypedTypeDecl::Interface(base),
            TypedTypeDecl::Interface(derived),
            TypedTypeDecl::Interface(method_child),
        ];
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("Derived", vec![Type::Number]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(fields["value"].ty, function);
        assert!(matches!(
            bodies
                .expand_one(&reference("Methods", vec![Type::Number]))
                .unwrap(),
            Type::InterfaceRef { .. }
        ));
    }

    #[test]
    fn heritage_only_dependency_is_selected_for_local_validator() {
        let mut dependency = crate::PackageDeclaration::with_package("@test/base");
        let mangled = crate::mangle::package_symbol("@test/base", "Base");
        dependency.types.insert(
            "Base".into(),
            crate::TypeSymbol {
                name: "Base".into(),
                mangled_name: mangled.clone(),
                declaration_span: crate::Span::at(crate::FileId(0)),
                kind: TypeKind::Interface {
                    extends: vec![],
                    generics: Default::default(),
                    methods: BTreeMap::new(),
                    properties: BTreeMap::from([(
                        "inherited".into(),
                        crate::PropertySig {
                            ty: Type::String,
                            optional: false,
                            readonly: false,
                            intrinsic: false,
                            doc: None,
                        },
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                    call: None,
                    construct: None,
                    dispatch: crate::Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        let imported =
            Type::interface_ref(crate::Package("@test/base".into()), "Base", mangled, vec![]);
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types.push(TypedTypeDecl::Interface(declaration(
            "Derived",
            vec![imported],
            Type::Number,
        )));
        let analysis =
            crate::codegen::analysis::CodegenAnalysis::collect(&ast, &[&dependency]).unwrap();
        let usage = analysis.dependency_usage.finish(&[&dependency]);
        let dependencies = [&dependency];
        let selected = usage.dependency_types(&dependencies);
        let bodies = ValidatorBodies::collect(&ast, &selected).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("Derived", vec![Type::Number]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(fields["inherited"].ty, Type::String);
    }

    #[test]
    fn inherited_generic_arguments_with_crossing_names_are_simultaneous() {
        let mut base = declaration("Base", vec![], Type::TypeVar("T".into()));
        base.generics = crate::GenericParameters::unconstrained(vec!["T".into(), "U".into()]);
        let mut derived = declaration(
            "Derived",
            vec![reference(
                "Base",
                vec![Type::TypeVar("U".into()), Type::Number],
            )],
            Type::Boolean,
        );
        derived.generics = crate::GenericParameters::unconstrained(vec!["U".into()]);
        derived.members.clear();
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types = vec![
            TypedTypeDecl::Interface(base),
            TypedTypeDecl::Interface(derived),
        ];
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("Derived", vec![Type::String]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(fields["value"].ty, Type::String);
    }

    #[test]
    fn raw_intersection_heritage_meets_overlapping_property_types() {
        let mut derived = declaration(
            "Derived",
            vec![Type::intersection(
                [Type::Number, Type::union(vec![Type::Number, Type::String])]
                    .into_iter()
                    .map(|ty| Type::Object {
                        fields: BTreeMap::from([("x".into(), ObjectField::required(ty))]),
                        index: None,
                        more_indexes: Vec::new(),
                    })
                    .collect(),
            )],
            Type::Boolean,
        );
        derived.members.clear();
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types.push(TypedTypeDecl::Interface(derived));
        let bodies = ValidatorBodies::collect(&ast, []).unwrap();
        let Type::Object { fields, .. } = bodies
            .expand_one(&reference("Derived", vec![Type::Number]))
            .unwrap()
        else {
            panic!("data object");
        };
        assert_eq!(fields["x"].ty, Type::Number);
    }

    #[test]
    fn cyclic_heritage_metadata_returns_a_limit_error() {
        let mut ast = TypedAst::new();
        ast.package_name = "main".into();
        ast.types.push(TypedTypeDecl::Interface(declaration(
            "Cycle",
            vec![reference("Cycle", vec![Type::TypeVar("T".into())])],
            Type::Number,
        )));
        assert!(matches!(
            ValidatorBodies::collect(&ast, []),
            Err(TypeTooLarge::Depth)
        ));
    }
}
