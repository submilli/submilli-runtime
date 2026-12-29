//! Size and depth bounds for [`Type`] values.
//!
//! Types are trees: an alias or generic body that mentions its parameter twice
//! holds two copies of the argument, so instantiation can double a type's size
//! at every level. Every recursive walk over a type (clone, drop, equality,
//! assignability, lowering) costs time proportional to its size and stack
//! proportional to its depth. Substitution therefore builds under a
//! [`TypeBudget`] and stops at the limit instead of materializing the result,
//! and composed types are checked with [`check`] where they are recorded.
//!
//! A bound on each type does not bound how often a program rebuilds or compares
//! large types, so every substitution and comparison also draws from the work
//! allowance of its compiler phase, held in [`TypeLimits`].

use std::cell::Cell;

use crate::Type;
use crate::compiler_error::{CompilerFailure, CompilerStage};
use crate::compiler_limits::{
    MAX_OPEN_INTERSECTIONS, MAX_TYPE_DEPTH, MAX_TYPE_NODES, MAX_TYPE_WORK,
};
use crate::span::Span;

/// A type limit or operational failure encountered while validating a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeTooLarge {
    InvalidTemplate,
    /// An intersection with fewer than two members, which
    /// [`Type::intersection`] never builds.
    InvalidIntersection,
    /// Temporary traversal storage could not be allocated.
    Allocation,
    Nodes,
    Depth,
    /// Dependency namespace containers or qualified paths exceed their limits.
    NamespaceMetadata,
    /// The phase's allowance for building and comparing types is spent.
    Work,
}

impl TypeTooLarge {
    pub fn into_failure(self, stage: CompilerStage, span: Option<Span>) -> CompilerFailure {
        if matches!(
            self,
            Self::Allocation | Self::InvalidTemplate | Self::InvalidIntersection
        ) {
            return CompilerFailure::Internal {
                stage,
                span,
                message: self.to_string(),
            };
        }
        let help = match self {
            Self::Allocation | Self::InvalidTemplate | Self::InvalidIntersection => Vec::new(),
            Self::NamespaceMetadata => vec![
                "reduce namespace nesting, exported namespace count, or qualified name lengths".into(),
            ],
            Self::Nodes => vec![
                "every place a type mentions another copies it: a value or type parameter used twice in an object, or an alias or generic that uses its parameter twice, doubles the type at each level of nesting".into(),
                "declare repeated shapes as an `interface` (interface references are not copied), or nest fewer levels".into(),
            ],
            Self::Depth => vec![
                "each object, array, union or alias wrapped around a type adds a level, including types inferred from nested values".into(),
                "declare intermediate shapes as an `interface`, or nest fewer levels".into(),
            ],
            Self::Work => vec![
                "building types by instantiating generics and inherited members, and comparing them, has a total budget per compilation; a runtime type check of an interface also compares each collection type built from the literals in its fields".into(),
                "instantiate or compare large types fewer times, shorten long `extends` chains, or name large literal unions in fewer runtime-checked interfaces".into(),
            ],
        };
        CompilerFailure::Limit {
            stage,
            span,
            message: self.to_string(),
            help,
        }
    }
}

impl std::fmt::Display for TypeTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTemplate => {
                f.write_str("template type has inconsistent parts and substitutions")
            }
            Self::InvalidIntersection => {
                f.write_str("intersection type has fewer than two members")
            }
            Self::Allocation => f.write_str("could not allocate type traversal frames"),
            Self::NamespaceMetadata => write!(
                f,
                "namespace metadata exceeds compiler limits ({} levels, {} namespaces, {} qualified-path bytes)",
                crate::compiler_limits::MAX_NAMESPACE_DEPTH,
                crate::compiler_limits::MAX_NAMESPACE_NODES,
                crate::compiler_limits::MAX_NAMESPACE_PATH_BYTES,
            ),
            Self::Nodes => write!(
                f,
                "type is larger than the compiler limit of {MAX_TYPE_NODES} parts"
            ),
            Self::Depth => write!(
                f,
                "type nesting exceeds the compiler limit of {MAX_TYPE_DEPTH} levels"
            ),
            Self::Work => write!(
                f,
                "building and comparing types takes more than the compiler limit of {MAX_TYPE_WORK} steps"
            ),
        }
    }
}

impl std::error::Error for TypeTooLarge {}

/// Size and depth of a type, as counted by [`measure`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeExtent {
    /// Number of [`Type`] nodes.
    pub nodes: u64,
    /// Nodes on the longest root-to-leaf path; a leaf type has depth 1.
    pub depth: u32,
}

/// Measures `ty` without recursion, stopping once either count exceeds its
/// bound; a stopped measurement reports the count that crossed it. Temporary
/// ancestor-frame allocation failures are returned without a partial extent.
pub fn measure(ty: &Type, max_nodes: u64, max_depth: u32) -> Result<TypeExtent, TypeTooLarge> {
    let invalid = Cell::new(None);
    let extent = crate::type_walk::measure(ty, max_nodes, max_depth, |ty| {
        match ty {
            Type::TemplateLiteral {
                parts,
                substitutions,
            } if parts.len() != substitutions.len().saturating_add(1) => {
                invalid.set(Some(TypeTooLarge::InvalidTemplate));
            }
            Type::Intersection(members) if members.len() < 2 => {
                invalid.set(Some(TypeTooLarge::InvalidIntersection));
            }
            _ => {}
        }
        TypeChildren::new(ty)
    })
    .map_err(|_| TypeTooLarge::Allocation)?;
    if let Some(invalid) = invalid.get() {
        return Err(invalid);
    }
    Ok(extent)
}

/// Rejects a type beyond [`MAX_TYPE_NODES`] or [`MAX_TYPE_DEPTH`].
pub fn check(ty: &Type) -> Result<(), TypeTooLarge> {
    let extent = measure(ty, MAX_TYPE_NODES, MAX_TYPE_DEPTH)?;
    if extent.depth > MAX_TYPE_DEPTH {
        return Err(TypeTooLarge::Depth);
    }
    if extent.nodes > MAX_TYPE_NODES {
        return Err(TypeTooLarge::Nodes);
    }
    Ok(())
}

/// Nodes built so far by one substitution, which must stay within the type
/// limits and the phase's work allowance. A substitution charges each node
/// before building it, so an oversized result stops within the limit rather
/// than after the fact.
#[derive(Debug)]
pub struct TypeBudget<'a> {
    nodes: u64,
    work_left: &'a Cell<u64>,
}

impl TypeBudget<'_> {
    /// Charges one node built at `depth` (the root is at depth 1).
    pub fn charge(&mut self, depth: u32) -> Result<(), TypeTooLarge> {
        self.charge_extent(TypeExtent { nodes: 1, depth })
    }

    /// Charges a copy of `ty` placed at `depth`.
    pub fn charge_copy(&mut self, ty: &Type, depth: u32) -> Result<(), TypeTooLarge> {
        let remaining_nodes = MAX_TYPE_NODES.saturating_sub(self.nodes);
        let remaining_depth = MAX_TYPE_DEPTH.saturating_sub(depth.saturating_sub(1));
        let extent = measure(ty, remaining_nodes, remaining_depth)?;
        self.charge_extent(TypeExtent {
            nodes: extent.nodes,
            depth: depth.saturating_sub(1).saturating_add(extent.depth),
        })
    }

    fn charge_extent(&mut self, extent: TypeExtent) -> Result<(), TypeTooLarge> {
        if extent.depth > MAX_TYPE_DEPTH {
            return Err(TypeTooLarge::Depth);
        }
        self.nodes = self.nodes.saturating_add(extent.nodes);
        if self.nodes > MAX_TYPE_NODES {
            return Err(TypeTooLarge::Nodes);
        }
        self.charge_work(extent.nodes)
    }

    /// Charges traversal work that does not build a result node.
    pub fn charge_work(&mut self, units: u64) -> Result<(), TypeTooLarge> {
        let work_left = self
            .work_left
            .get()
            .checked_sub(units)
            .ok_or(TypeTooLarge::Work)?;
        self.work_left.set(work_left);
        Ok(())
    }
}

/// Type limit state for one compiler phase: the work allowance its
/// substitutions and comparisons draw from, the method comparisons open
/// across assignability walks, how many index-value intersections are open
/// (which bounds their re-entry), and the first limit met where the caller
/// could not return an error, such as inside assignability or diagnostic
/// rendering. Such a caller continues with [`Type::Error`], which suppresses
/// follow-on diagnostics, and the phase turns the recorded failure into a
/// compiler limit error at its next checkpoint, so compilation never succeeds
/// past it.
pub struct TypeLimits {
    work_left: Cell<u64>,
    exceeded: Cell<Option<TypeTooLarge>>,
    method_comparisons: Cell<Vec<(crate::MethodSig, crate::MethodSig)>>,
    /// How many index-value intersections are open (see
    /// [`enter_intersection`](Self::enter_intersection)).
    open_intersections: Cell<u32>,
}

impl std::fmt::Debug for TypeLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeLimits")
            .field("work_left", &self.work_left)
            .field("exceeded", &self.exceeded)
            .field("open_intersections", &self.open_intersections)
            .finish_non_exhaustive()
    }
}

/// An open index-value intersection; closing it on drop.
#[doc(hidden)]
pub struct OpenIntersection<'a>(&'a Cell<u32>);

impl Drop for OpenIntersection<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

impl Default for TypeLimits {
    fn default() -> Self {
        Self {
            work_left: Cell::new(MAX_TYPE_WORK),
            exceeded: Cell::new(None),
            method_comparisons: Cell::default(),
            open_intersections: Cell::new(0),
        }
    }
}

impl TypeLimits {
    /// Limits whose phase may build only `nodes` by substitution.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[doc(hidden)]
    pub fn with_work_allowance(nodes: u64) -> Self {
        Self {
            work_left: Cell::new(nodes),
            exceeded: Cell::new(None),
            method_comparisons: Cell::default(),
            open_intersections: Cell::new(0),
        }
    }

    /// Unification may start a new assignability walk. Keep method coinduction
    /// across those walks, and bound native depth for non-repeating comparisons.
    #[doc(hidden)]
    pub fn compare_methods(
        &self,
        actual: &crate::MethodSig,
        expected: &crate::MethodSig,
        compare: impl FnOnce() -> Result<bool, TypeTooLarge>,
    ) -> Result<bool, TypeTooLarge> {
        let mut active = self.method_comparisons.take();
        if active.iter().any(|(a, b)| a == actual && b == expected) {
            self.method_comparisons.set(active);
            return Ok(true);
        }
        if active.len() >= MAX_TYPE_DEPTH as usize {
            self.method_comparisons.set(active);
            return Err(TypeTooLarge::Depth);
        }
        if active.try_reserve(1).is_err() {
            self.method_comparisons.set(active);
            return Err(TypeTooLarge::Allocation);
        }
        let mut budget = self.budget();
        let mut copied = Ok(());
        for signature in [actual, expected] {
            crate::package_declaration::method_types(signature, &mut |ty| {
                if copied.is_ok() {
                    copied = budget.charge_copy(ty, 1);
                }
            });
        }
        if let Err(limit) = copied {
            self.method_comparisons.set(active);
            return Err(limit);
        }
        active.push((actual.clone(), expected.clone()));
        // The stack is back in phase state before re-entering inference.
        self.method_comparisons.set(active);
        let result = compare();
        let mut active = self.method_comparisons.take();
        active.pop();
        self.method_comparisons.set(active);
        result
    }

    /// A budget for one substitution, drawing on this phase's work allowance.
    pub fn budget(&self) -> TypeBudget<'_> {
        TypeBudget {
            nodes: 0,
            work_left: &self.work_left,
        }
    }

    /// The type, or [`Type::Error`] after recording why it was not built.
    pub fn type_or_error(&self, result: Result<Type, TypeTooLarge>) -> Type {
        result.unwrap_or_else(|exceeded| {
            self.record(exceeded);
            Type::Error
        })
    }

    /// Spends `units` of the phase's work allowance on work other than
    /// building types, such as comparing them. False once a limit has been
    /// recorded, including the allowance running out now.
    pub fn spend_work(&self, units: u64) -> bool {
        if self.limit_reached() {
            return false;
        }
        let Some(left) = self.work_left.get().checked_sub(units) else {
            self.record(TypeTooLarge::Work);
            return false;
        };
        self.work_left.set(left);
        true
    }

    /// The value, or `None` after recording why it was not built.
    pub fn ok_or_record<T>(&self, result: Result<T, TypeTooLarge>) -> Option<T> {
        result.map_err(|exceeded| self.record(exceeded)).ok()
    }

    /// Whether a failure is recorded and not yet taken. Diagnostics reported
    /// meanwhile may describe the `Type::Error` stand-in rather than the source.
    pub fn limit_reached(&self) -> bool {
        self.exceeded.get().is_some()
    }

    /// Records `exceeded` unless a failure is already recorded: later ones may
    /// be consequences of the first.
    pub fn record(&self, exceeded: TypeTooLarge) {
        if self.exceeded.get().is_none() {
            self.exceeded.set(Some(exceeded));
        }
    }

    /// Opens one index-value intersection, which relates its values and may
    /// open another. `None` once [`MAX_OPEN_INTERSECTIONS`] are open: the
    /// caller then keeps the plain intersection, which needs no relating, so
    /// the recursion ends whatever path led back to it.
    #[doc(hidden)]
    pub fn enter_intersection(&self) -> Option<OpenIntersection<'_>> {
        let open = self.open_intersections.get();
        (open < MAX_OPEN_INTERSECTIONS).then(|| {
            self.open_intersections.set(open.saturating_add(1));
            OpenIntersection(&self.open_intersections)
        })
    }

    /// The recorded failure, clearing it.
    pub fn take(&self) -> Result<(), TypeTooLarge> {
        match self.exceeded.take() {
            Some(exceeded) => Err(exceeded),
            None => Ok(()),
        }
    }
}

/// How many types [`for_each_child`] visits directly inside `ty`.
#[doc(hidden)]
pub fn child_count(ty: &Type) -> usize {
    match ty {
        Type::Function {
            params,
            predicate,
            generics,
            ..
        } => params
            .len()
            .saturating_add(1)
            .saturating_add(usize::from(predicate.is_some()))
            .saturating_add(generics.constraints.len())
            .saturating_add(generics.defaults.len()),
        Type::Object {
            fields,
            index,
            more_indexes,
        } => fields.len().saturating_add(
            2_usize.saturating_mul(usize::from(index.is_some()).saturating_add(more_indexes.len())),
        ),
        Type::Array(_) | Type::Readonly(_) => 1,
        Type::Tuple(tuple) => tuple
            .elements
            .len()
            .saturating_add(usize::from(tuple.variadic.is_some())),
        Type::TemplateLiteral {
            substitutions: members,
            ..
        }
        | Type::Union(members) => members.len(),
        Type::Refined { .. } | Type::IndexedAccess { .. } => 2,
        Type::KeyOf(_) => 1,
        Type::Mapped { name, .. } => usize::from(name.is_some()).saturating_add(2),
        Type::Conditional {
            infer_constraints, ..
        } => infer_constraints.iter().flatten().count().saturating_add(4),
        Type::Intersection(members) => members.len(),
        Type::InterfaceRef { args, .. }
        | Type::ClassRef { args, .. }
        | Type::AliasRef { args, .. } => args.len(),
        Type::Alias { args, .. } => args.len().saturating_add(1),
        Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::Uint8Array
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Unknown
        | Type::NonPrimitive
        | Type::Error
        | Type::Never
        | Type::TypeVar(_)
        | Type::GenericParam { .. }
        | Type::NumberEnum { .. }
        | Type::StringEnum { .. } => 0,
    }
}

/// The type variables free in `ty`: those no function type's own type
/// parameters, conditional `infer` or mapped key inside it binds.
pub fn free_type_vars(ty: &Type) -> std::collections::BTreeSet<String> {
    fn collect(ty: &Type, bound: &mut Vec<String>, out: &mut std::collections::BTreeSet<String>) {
        let binders: &[String] = match ty {
            Type::TypeVar(name) => {
                if !bound.contains(name) {
                    out.insert(name.clone());
                }
                return;
            }
            Type::Function { generics, .. } => &generics.names,
            Type::Conditional { infers, .. } => infers,
            Type::Mapped { key, .. } => std::slice::from_ref(key),
            _ => &[],
        };
        let depth = bound.len();
        bound.extend(binders.iter().cloned());
        for_each_child(ty, |child| collect(child, bound, out));
        bound.truncate(depth);
    }
    let mut out = std::collections::BTreeSet::new();
    collect(ty, &mut Vec::new(), &mut out);
    out
}

/// `ty`, a generic function type, with each of its own type parameters that
/// `avoid` names renamed to a fresh name (`T_1`, …), so substituting values
/// that name them doesn't capture them. Any other type is returned as it is.
pub fn rename_capturing_binders(ty: &Type, avoid: &std::collections::BTreeSet<String>) -> Type {
    let Type::Function { generics, .. } = ty else {
        return ty.clone();
    };
    let mut taken: std::collections::BTreeSet<String> = avoid.clone();
    taken.extend(
        generics
            .names
            .iter()
            .chain(generics.constraints.keys())
            .chain(generics.defaults.keys())
            .cloned(),
    );
    let mut used = std::collections::BTreeSet::new();
    let mut pending = vec![ty];
    while let Some(node) = pending.pop() {
        if let Type::TypeVar(name) | Type::GenericParam { name, .. } = node {
            used.insert(name.clone());
        }
        for_each_child(node, |child| pending.push(child));
    }
    taken.extend(used);
    let mut renames: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for name in generics.names.iter().filter(|name| avoid.contains(*name)) {
        let fresh = (1u32..)
            .map(|index| format!("{name}_{index}"))
            .find(|candidate| !taken.contains(candidate))
            .unwrap_or_else(|| format!("{name}_"));
        taken.insert(fresh.clone());
        renames.insert(name.clone(), fresh);
    }
    let rename = |name: &str| renames.get(name).cloned().map(Type::TypeVar);
    let rename_name = |name: &String| renames.get(name).cloned().unwrap_or_else(|| name.clone());
    let rename_map = |entries: &std::collections::BTreeMap<String, Type>| {
        Box::new(
            entries
                .iter()
                .map(|(name, ty)| (rename_name(name), substitute_type_vars(ty, &rename)))
                .collect(),
        )
    };
    let body = substitute_type_vars(
        &ty.clone().with_type_parameters(Default::default()),
        &rename,
    );
    let renamed_generics = crate::GenericParameters {
        names: generics.names.iter().map(rename_name).collect(),
        constraints: rename_map(&generics.constraints),
        defaults: rename_map(&generics.defaults),
    };
    body.with_type_parameters(renamed_generics)
}

/// Whether `ty` or any type inside it satisfies `test`.
pub fn any_node(ty: &Type, test: &dyn Fn(&Type) -> bool) -> bool {
    let mut pending = vec![ty];
    while let Some(ty) = pending.pop() {
        if test(ty) {
            return true;
        }
        for_each_child(ty, |child| pending.push(child));
    }
    false
}

/// Calls `visit` on each type directly inside `ty`.
pub fn for_each_child<'t>(ty: &'t Type, mut visit: impl FnMut(&'t Type)) {
    match ty {
        Type::Function {
            params,
            ret,
            predicate,
            generics,
            ..
        } => {
            params.iter().for_each(&mut visit);
            visit(ret);
            if let Some(predicate) = predicate {
                visit(&predicate.asserted_type);
            }
            generics.constraints.values().for_each(&mut visit);
            generics.defaults.values().for_each(&mut visit);
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            fields.values().for_each(|field| visit(&field.ty));
            for index in crate::stored_index_signatures(index, more_indexes) {
                visit(&index.key);
                visit(&index.value);
            }
        }
        Type::Array(inner) | Type::Readonly(inner) | Type::KeyOf(inner) => visit(inner),
        Type::IndexedAccess { object, index } => {
            visit(object);
            visit(index);
        }
        Type::Mapped {
            constraint,
            name,
            template,
            ..
        } => {
            visit(constraint);
            if let Some(name) = name {
                visit(name);
            }
            visit(template);
        }
        Type::Conditional {
            check,
            extends,
            infer_constraints,
            true_ty,
            false_ty,
            ..
        } => {
            visit(check);
            visit(extends);
            visit(true_ty);
            visit(false_ty);
            infer_constraints.iter().flatten().for_each(&mut visit);
        }
        Type::Tuple(members) => {
            members.elements.iter().for_each(&mut visit);
            if let Some(variadic) = &members.variadic {
                visit(&variadic.ty);
            }
        }
        Type::TemplateLiteral {
            substitutions: members,
            ..
        }
        | Type::Union(members)
        | Type::Intersection(members) => members.iter().for_each(visit),
        Type::Refined { original, ty } => {
            visit(original);
            visit(ty);
        }
        Type::InterfaceRef { args, .. }
        | Type::ClassRef { args, .. }
        | Type::AliasRef { args, .. } => args.iter().for_each(visit),
        Type::Alias { args, ty, .. } => {
            args.iter().for_each(&mut visit);
            visit(ty);
        }
        Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::Uint8Array
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Unknown
        | Type::NonPrimitive
        | Type::Error
        | Type::Never
        | Type::TypeVar(_)
        | Type::GenericParam { .. }
        | Type::NumberEnum { .. }
        | Type::StringEnum { .. } => {}
    }
}

/// [`map_children`] for a `map` that can't fail.
pub fn map_children_infallible(ty: &Type, mut map: impl FnMut(&Type) -> Type) -> Type {
    let mapped: Result<Type, std::convert::Infallible> = map_children(ty, |child| Ok(map(child)));
    match mapped {
        Ok(ty) => ty,
        Err(never) => match never {},
    }
}

/// `ty` with each type directly inside it replaced by `map`'s result, in the
/// order [`for_each_child`] visits them; a leaf is cloned. Unions are rebuilt
/// through [`Type::union`], so substitutions that collapse members keep the
/// canonical form.
pub fn map_children<E>(
    ty: &Type,
    mut map: impl FnMut(&Type) -> Result<Type, E>,
) -> Result<Type, E> {
    let mut map_all = |types: &[Type]| types.iter().map(&mut map).collect::<Result<Vec<_>, E>>();
    Ok(match ty {
        Type::Function {
            generics,
            params,
            ret,
            predicate,
            has_rest,
            optional,
        } => {
            let params = map_all(params)?;
            let ret = Box::new(map(ret)?);
            let predicate = match predicate {
                Some(predicate) => Some(Box::new(crate::TypePredicate {
                    parameter_index: predicate.parameter_index,
                    asserted_type: map(&predicate.asserted_type)?,
                    kind: predicate.kind,
                    subject: predicate.subject,
                })),
                None => None,
            };
            let constraints = generics
                .constraints
                .iter()
                .map(|(name, bound)| Ok((name.clone(), map(bound)?)))
                .collect::<Result<_, E>>()?;
            let defaults = generics
                .defaults
                .iter()
                .map(|(name, default)| Ok((name.clone(), map(default)?)))
                .collect::<Result<_, E>>()?;
            Type::Function {
                generics: crate::GenericParameters {
                    names: generics.names.clone(),
                    constraints: Box::new(constraints),
                    defaults: Box::new(defaults),
                },
                params,
                ret,
                predicate,
                has_rest: *has_rest,
                optional: *optional,
            }
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => Type::Object {
            more_indexes: more_indexes
                .iter()
                .map(|index| index.try_map_types(&mut map))
                .collect::<Result<_, E>>()?,
            fields: fields
                .iter()
                .map(|(name, field)| {
                    Ok((
                        name.clone(),
                        crate::ObjectField {
                            ty: map(&field.ty)?,
                            optional: field.optional,
                            readonly: field.readonly,
                            method: field.method,
                        },
                    ))
                })
                .collect::<Result<_, E>>()?,
            index: index
                .as_ref()
                .map(|index| index.try_map_types(&mut map))
                .transpose()?,
        },
        Type::Array(inner) => Type::Array(Box::new(map(inner)?)),
        Type::Readonly(inner) => Type::Readonly(Box::new(map(inner)?)),
        Type::KeyOf(inner) => Type::KeyOf(Box::new(map(inner)?)),
        Type::IndexedAccess { object, index } => Type::IndexedAccess {
            object: Box::new(map(object)?),
            index: Box::new(map(index)?),
        },
        Type::Mapped {
            key,
            constraint,
            name,
            template,
            optional,
            readonly,
        } => Type::Mapped {
            key: key.clone(),
            constraint: Box::new(map(constraint)?),
            name: match name {
                Some(name) => Some(Box::new(map(name)?)),
                None => None,
            },
            template: Box::new(map(template)?),
            optional: *optional,
            readonly: *readonly,
        },
        Type::Conditional {
            check,
            extends,
            infers,
            infer_constraints,
            true_ty,
            false_ty,
        } => Type::Conditional {
            check: Box::new(map(check)?),
            extends: Box::new(map(extends)?),
            infers: infers.clone(),
            infer_constraints: infer_constraints
                .iter()
                .map(|constraint| constraint.as_ref().map(&mut map).transpose())
                .collect::<Result<_, _>>()?,
            true_ty: Box::new(map(true_ty)?),
            false_ty: Box::new(map(false_ty)?),
        },
        Type::Intersection(members) => Type::intersection(map_all(members)?),
        Type::Tuple(members) => Type::Tuple(crate::types::TupleType {
            elements: map_all(&members.elements)?,
            optional: members.optional,
            variadic: members
                .variadic
                .as_ref()
                .map(|variadic| {
                    Ok(crate::types::Variadic {
                        at: variadic.at,
                        ty: Box::new(map(&variadic.ty)?),
                    })
                })
                .transpose()?,
        }),
        Type::TemplateLiteral {
            parts,
            substitutions,
        } => Type::TemplateLiteral {
            parts: parts.clone(),
            substitutions: map_all(substitutions)?,
        },
        Type::Union(members) => Type::union(map_all(members)?),
        Type::Refined { original, ty } => Type::Refined {
            original: Box::new(map(original)?),
            ty: Box::new(map(ty)?),
        },
        Type::InterfaceRef {
            mangled,
            package,
            name,
            args,
        } => Type::InterfaceRef {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: map_all(args)?,
        },
        Type::ClassRef {
            mangled,
            package,
            name,
            args,
        } => Type::ClassRef {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: map_all(args)?,
        },
        Type::AliasRef {
            mangled,
            package,
            name,
            args,
        } => Type::AliasRef {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: map_all(args)?,
        },
        Type::Alias {
            mangled,
            package,
            name,
            args,
            ty: inner,
        } => {
            let args = map_all(args)?;
            Type::Alias {
                mangled: mangled.clone(),
                package: package.clone(),
                name: name.clone(),
                args,
                ty: Box::new(map(inner)?),
            }
        }
        Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::Uint8Array
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Unknown
        | Type::NonPrimitive
        | Type::Error
        | Type::Never
        | Type::TypeVar(_)
        | Type::GenericParam { .. }
        | Type::NumberEnum { .. }
        | Type::StringEnum { .. } => ty.clone(),
    })
}

/// `ty` with each free `Type::TypeVar` that `lookup` knows replaced. Names a
/// generic function type, a mapped type or a conditional type binds inside
/// `ty` are not free there, so they are left alone (the bound-name contract
/// keeps them distinct from the names a caller substitutes, but this does not
/// rely on it).
pub fn substitute_type_vars(ty: &Type, lookup: &dyn Fn(&str) -> Option<Type>) -> Type {
    // A generic function type's own type parameter that a substituted value
    // names is renamed first, so the value isn't captured.
    if let Type::Function { generics, .. } = ty
        && !generics.is_empty()
    {
        let avoid: std::collections::BTreeSet<String> = free_type_vars(ty)
            .iter()
            .filter_map(|name| lookup(name))
            .flat_map(|value| free_type_vars(&value))
            .collect();
        if generics.names.iter().any(|name| avoid.contains(name)) {
            return substitute_type_vars(&rename_capturing_binders(ty, &avoid), lookup);
        }
    }
    let bound: &[String] = match ty {
        Type::TypeVar(name) => return lookup(name).unwrap_or_else(|| ty.clone()),
        Type::Function { generics, .. } => &generics.names,
        Type::Conditional { infers, .. } => infers,
        Type::Mapped { key, .. } => std::slice::from_ref(key),
        _ => &[],
    };
    let inner = |name: &str| {
        if bound.iter().any(|bound| bound == name) {
            None
        } else {
            lookup(name)
        }
    };
    match map_children(ty, |child| {
        Ok::<_, std::convert::Infallible>(substitute_type_vars(child, &inner))
    }) {
        Ok(Type::Tuple(tuple)) => tuple.normalize(),
        Ok(ty) => ty,
        Err(never) => match never {},
    }
}

/// Normalizes a variadic [`Type::Tuple`] while charging `budget` for union
/// distribution and tuple splicing, matching TypeScript's
/// `createNormalizedTupleType`.
pub fn normalize_tuple(ty: Type, budget: &mut TypeBudget<'_>) -> Result<Type, TypeTooLarge> {
    let Type::Tuple(tuple) = ty else {
        return Ok(ty);
    };
    normalize_tuple_with(tuple, 1, budget)
}

/// Normalizes a variadic [`crate::types::TupleType`] with a fixed depth cap.
pub(crate) fn normalize_tuple_unbudgeted(tuple: crate::types::TupleType) -> Type {
    match normalize_tuple_with(tuple, 1, &mut DepthLimit) {
        Ok(ty) => ty,
        Err(never) => match never {},
    }
}

trait NormalizeGuard {
    type Error;
    fn enter(&mut self, depth: u32) -> Result<bool, Self::Error>;
    fn copy(&mut self, ty: &Type, depth: u32) -> Result<(), Self::Error>;
    fn splice(&mut self, a: usize, b: usize) -> Result<usize, Self::Error>;
}

impl NormalizeGuard for TypeBudget<'_> {
    type Error = TypeTooLarge;
    fn enter(&mut self, depth: u32) -> Result<bool, TypeTooLarge> {
        self.charge(depth)?;
        Ok(true)
    }
    fn copy(&mut self, ty: &Type, depth: u32) -> Result<(), TypeTooLarge> {
        self.charge_copy(ty, depth)
    }
    fn splice(&mut self, a: usize, b: usize) -> Result<usize, TypeTooLarge> {
        let total = a.checked_add(b).ok_or(TypeTooLarge::Nodes)?;
        self.charge_work(total as u64)?;
        Ok(total)
    }
}

struct DepthLimit;

impl NormalizeGuard for DepthLimit {
    type Error = std::convert::Infallible;
    fn enter(&mut self, depth: u32) -> Result<bool, Self::Error> {
        Ok(depth <= 32)
    }
    fn copy(&mut self, _ty: &Type, _depth: u32) -> Result<(), Self::Error> {
        Ok(())
    }
    fn splice(&mut self, a: usize, b: usize) -> Result<usize, Self::Error> {
        Ok(a.saturating_add(b))
    }
}

fn normalize_tuple_with<G: NormalizeGuard>(
    tuple: crate::types::TupleType,
    depth: u32,
    guard: &mut G,
) -> Result<Type, G::Error> {
    let at = tuple.fixed_prefix_len();
    let suffix_len = tuple.suffix_len();
    let prefix_optional = if suffix_len == 0 {
        tuple.optional.min(at)
    } else {
        0
    };
    let Some(variadic) = tuple.variadic else {
        return Ok(Type::Tuple(tuple));
    };
    if !guard.enter(depth)? {
        return Ok(Type::Tuple(crate::types::TupleType {
            elements: tuple.elements,
            optional: prefix_optional,
            variadic: Some(variadic),
        }));
    }
    match variadic.ty.peel() {
        Type::Never => Ok(Type::Never),
        Type::Union(members) => {
            let mut distributed = Vec::with_capacity(members.len());
            for member in members {
                for element in &tuple.elements {
                    guard.copy(element, depth.saturating_add(1))?;
                }
                distributed.push(normalize_tuple_with(
                    crate::types::TupleType {
                        elements: tuple.elements.clone(),
                        optional: prefix_optional,
                        variadic: Some(crate::types::Variadic {
                            at,
                            ty: Box::new(member.clone()),
                        }),
                    },
                    depth.saturating_add(1),
                    guard,
                )?);
            }
            Ok(Type::union(distributed))
        }
        Type::Array(elem) => {
            if tuple.elements.is_empty() {
                Ok(Type::Array(elem.clone()))
            } else {
                Ok(Type::Tuple(crate::types::TupleType {
                    elements: tuple.elements,
                    optional: prefix_optional,
                    variadic: Some(crate::types::Variadic {
                        at,
                        ty: Box::new(Type::Array(elem.clone())),
                    }),
                }))
            }
        }
        Type::Tuple(inner) => {
            let total = guard.splice(tuple.elements.len(), inner.elements.len())?;
            let inner_at = inner.fixed_prefix_len();
            let inner_has_suffix = inner.has_suffix();
            let inner_optional = inner.optional.min(inner.elements.len());
            let mut elements = Vec::with_capacity(total);
            if let Some(prefix) = tuple.elements.get(..at) {
                elements.extend(prefix.iter().cloned());
            }
            elements.extend(inner.elements.iter().cloned());
            if let Some(suffix) = tuple.elements.get(at..) {
                elements.extend(suffix.iter().cloned());
            }
            let optional = if suffix_len > 0 || inner_has_suffix {
                0
            } else if inner.required_len() == 0 {
                prefix_optional.saturating_add(inner_optional)
            } else {
                inner_optional
            };
            let next_variadic = inner
                .variadic
                .as_ref()
                .map(|inner_v| crate::types::Variadic {
                    at: at.saturating_add(inner_at),
                    ty: inner_v.ty.clone(),
                });
            let merged = crate::types::TupleType {
                elements,
                optional,
                variadic: next_variadic,
            };
            if merged.variadic.is_some() {
                normalize_tuple_with(merged, depth.saturating_add(1), guard)
            } else {
                Ok(Type::Tuple(merged))
            }
        }
        _ => Ok(Type::Tuple(crate::types::TupleType {
            elements: tuple.elements,
            optional: prefix_optional,
            variadic: Some(crate::types::Variadic {
                at,
                ty: variadic.ty,
            }),
        })),
    }
}

/// Borrowed child sources in reverse declaration order. Fixed trailing children
/// (return types, predicates and index values) precede the collection iterator.
struct TypeChildren<'a> {
    members: std::slice::Iter<'a, Type>,
    fields: Option<std::collections::btree_map::Values<'a, String, crate::ObjectField>>,
    /// A generic function type's bounds, which come after its trailing
    /// children.
    bounds: Option<std::collections::btree_map::Values<'a, String, Type>>,
    /// A generic function type's defaults, which come after its bounds.
    defaults: Option<std::collections::btree_map::Values<'a, String, Type>>,
    /// A conditional type's `infer` constraints, which come after its
    /// trailing children.
    constraints: std::iter::Flatten<std::slice::Iter<'a, Option<Type>>>,
    trailing: [Option<&'a Type>; 4],
    /// An object's signatures beyond the first, whose keys and values come
    /// before the trailing children (`index`'s), last first.
    more_indexes: std::slice::Iter<'a, crate::IndexSignature>,
    /// The value of the signature whose key `next` just gave.
    index_value: Option<&'a Type>,
}

impl<'a> TypeChildren<'a> {
    fn new(ty: &'a Type) -> Self {
        let mut children = Self {
            members: [].iter(),
            fields: None,
            bounds: None,
            defaults: None,
            constraints: [].iter().flatten(),
            trailing: [None; 4],
            more_indexes: [].iter(),
            index_value: None,
        };
        match ty {
            Type::Function {
                params,
                ret,
                predicate,
                generics,
                ..
            } => {
                children.bounds = Some(generics.constraints.values());
                children.defaults = Some(generics.defaults.values());
                children.members = params.iter();
                children.trailing[0] = Some(ret);
                children.trailing[1] = predicate.as_ref().map(|p| &p.asserted_type);
            }
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                children.fields = Some(fields.values());
                children.trailing[0] = index.as_ref().map(|index| index.key.as_ref());
                children.trailing[1] = index.as_ref().map(|index| index.value.as_ref());
                children.more_indexes = more_indexes.iter();
            }
            Type::Array(inner) | Type::Readonly(inner) | Type::KeyOf(inner) => {
                children.trailing[0] = Some(inner);
            }
            Type::IndexedAccess { object, index } => {
                children.trailing[0] = Some(object);
                children.trailing[1] = Some(index);
            }
            Type::Mapped {
                constraint,
                name,
                template,
                ..
            } => {
                children.trailing = [Some(constraint), name.as_deref(), Some(template), None];
            }
            Type::Conditional {
                check,
                extends,
                infer_constraints,
                true_ty,
                false_ty,
                ..
            } => {
                children.constraints = infer_constraints.iter().flatten();
                children.trailing = [Some(check), Some(extends), Some(true_ty), Some(false_ty)];
            }
            Type::Tuple(tuple) => {
                children.members = tuple.elements.iter();
                children.trailing[0] = tuple.variadic.as_ref().map(|variadic| variadic.ty.as_ref());
            }
            Type::TemplateLiteral {
                substitutions: members,
                ..
            }
            | Type::Union(members)
            | Type::Intersection(members)
            | Type::InterfaceRef { args: members, .. }
            | Type::ClassRef { args: members, .. }
            | Type::AliasRef { args: members, .. } => children.members = members.iter(),
            Type::Refined { original, ty } => {
                children.trailing[0] = Some(original);
                children.trailing[1] = Some(ty);
            }
            Type::Alias { args, ty, .. } => {
                children.members = args.iter();
                children.trailing[0] = Some(ty);
            }
            Type::Number
            | Type::NumberLiteral(_)
            | Type::BigInt
            | Type::BigIntLiteral(_)
            | Type::String
            | Type::StringLiteral(_)
            | Type::Uint8Array
            | Type::Boolean
            | Type::BooleanLiteral(_)
            | Type::Null
            | Type::Undefined
            | Type::Void
            | Type::Unknown
            | Type::NonPrimitive
            | Type::Error
            | Type::Never
            | Type::TypeVar(_)
            | Type::GenericParam { .. }
            | Type::NumberEnum { .. }
            | Type::StringEnum { .. } => {}
        }
        children
    }
}

impl<'a> Iterator for TypeChildren<'a> {
    type Item = &'a Type;

    fn next(&mut self) -> Option<Self::Item> {
        self.index_value
            .take()
            .or_else(|| {
                let index = self.more_indexes.next_back()?;
                self.index_value = Some(&index.key);
                Some(&index.value)
            })
            .or_else(|| self.defaults.as_mut()?.next_back())
            .or_else(|| self.bounds.as_mut()?.next_back())
            .or_else(|| self.constraints.next_back())
            .or_else(|| self.trailing.iter_mut().rev().find_map(Option::take))
            .or_else(|| self.fields.as_mut()?.next_back().map(|field| &field.ty))
            .or_else(|| self.members.next_back())
    }
}

#[cfg(test)]
pub mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::ObjectField;
    use crate::test_support::on_compiler_stack;

    /// A tuple of `n - 1` numbers: `n` nodes, depth 2.
    fn nodes(n: u64) -> Type {
        Type::Tuple((1..n).map(|_| Type::Number).collect::<Vec<_>>().into())
    }

    /// `depth - 1` arrays around a number.
    fn nested(depth: u32) -> Type {
        (1..depth).fold(Type::Number, |inner, _| Type::Array(Box::new(inner)))
    }

    #[test]
    fn method_comparisons_bound_depth_and_discard_failed_work() {
        fn nested(depth: u32, limits: &TypeLimits) -> Result<bool, TypeTooLarge> {
            let signature = crate::MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: vec![],
                ret: Type::NumberLiteral(crate::types::LiteralF64(f64::from(depth))),
                predicate: None,
                doc: None,
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            };
            limits.compare_methods(&signature, &signature, || nested(depth + 1, limits))
        }
        on_compiler_stack(|| {
            let limits = TypeLimits::default();
            assert_eq!(nested(0, &limits), Err(TypeTooLarge::Depth));
            let signature = crate::MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: vec![],
                ret: Type::Number,
                predicate: None,
                doc: None,
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            };
            assert_eq!(
                limits.compare_methods(&signature, &signature, || Ok(true)),
                Ok(true)
            );
        });
    }

    #[test]
    fn measure_counts_every_node_and_the_longest_path() {
        let ty = Type::union(vec![nested(4), Type::Null]);
        assert_eq!(
            measure(&ty, u64::MAX, u32::MAX).unwrap(),
            TypeExtent { nodes: 6, depth: 5 }
        );
    }

    #[test]
    fn measure_stops_once_a_bound_is_crossed() {
        on_compiler_stack(|| {
            let extent = measure(&nodes(1_000), 10, u32::MAX).unwrap();
            assert_eq!(extent.nodes, 11);
            let extent = measure(&nested(1_000), u64::MAX, 10).unwrap();
            assert_eq!(extent.depth, 11);
        });
    }

    #[test]
    fn wide_types_use_only_ancestor_frames() {
        let wide = nodes(100_001);
        for max_nodes in [0, 1, 7, 100_001] {
            let (extent, observed) = crate::type_walk::test_support::observe(None, || {
                measure(&wide, max_nodes, u32::MAX).unwrap()
            });
            assert_eq!(extent.nodes, 100_001.min(max_nodes + 1));
            assert!(observed.peak_frames <= 1);
            assert!(observed.reservations <= 1);
        }
        // Once a limit is crossed, even a pending reservation failure is irrelevant.
        let (extent, observed) = crate::type_walk::test_support::observe(Some(0), || {
            measure(&wide, 0, u32::MAX).unwrap()
        });
        assert_eq!(extent.nodes, 1);
        assert_eq!(observed.reservations, 0);
    }

    #[test]
    fn allocation_failure_is_preserved_by_validation_and_copy_charging() {
        let ty = nodes(3);
        let (result, _) = crate::type_walk::test_support::observe(Some(0), || check(&ty));
        assert_eq!(result, Err(TypeTooLarge::Allocation));
        let limits = TypeLimits::default();
        let (result, _) = crate::type_walk::test_support::observe(Some(0), || {
            limits.budget().charge_copy(&ty, 1)
        });
        assert_eq!(result, Err(TypeTooLarge::Allocation));
        assert_eq!(limits.work_left.get(), MAX_TYPE_WORK);
        let span = Span::at(crate::FileId(7));
        assert!(matches!(
            TypeTooLarge::Allocation.into_failure(CompilerStage::Infer, Some(span)),
            CompilerFailure::Internal { stage: CompilerStage::Infer, span: Some(s), .. } if s == span
        ));
        assert_eq!(check(&ty), Ok(()));
    }

    #[test]
    fn mixed_width_and_depth_keep_exact_counts_and_lifo_order() {
        let ty = Type::Tuple(crate::types::TupleType {
            elements: vec![nested(6), nodes(100_001), nested(3)],
            optional: 0,
            variadic: None,
        });
        let (extent, observed) = crate::type_walk::test_support::observe(None, || {
            measure(&ty, u64::MAX, u32::MAX).unwrap()
        });
        assert_eq!(
            extent,
            TypeExtent {
                nodes: 100_011,
                depth: 7
            }
        );
        assert_eq!(observed.peak_frames, 6);
        // The rightmost member is visited first, as in the former eager walk.
        assert_eq!(
            measure(&ty, 3, u32::MAX).unwrap(),
            TypeExtent { nodes: 4, depth: 4 }
        );
        assert_eq!(
            measure(&ty, u64::MAX, 0).unwrap(),
            TypeExtent { nodes: 1, depth: 1 }
        );
        let (failed, _) = crate::type_walk::test_support::observe(Some(1), || {
            measure(&nested(20), u64::MAX, u32::MAX)
        });
        assert_eq!(failed, Err(TypeTooLarge::Allocation));
    }

    #[test]
    fn check_admits_types_exactly_at_the_limits() {
        on_compiler_stack(|| {
            assert_eq!(check(&nodes(MAX_TYPE_NODES)), Ok(()));
            assert_eq!(check(&nodes(MAX_TYPE_NODES + 1)), Err(TypeTooLarge::Nodes));
            assert_eq!(check(&nested(MAX_TYPE_DEPTH)), Ok(()));
            assert_eq!(check(&nested(MAX_TYPE_DEPTH + 1)), Err(TypeTooLarge::Depth));
        });
    }

    #[test]
    fn a_copy_is_charged_at_the_depth_it_is_placed() {
        on_compiler_stack(a_copy_is_charged_at_the_depth_it_is_placed_inner);
    }

    fn a_copy_is_charged_at_the_depth_it_is_placed_inner() {
        let limits = TypeLimits::default();
        let mut budget = limits.budget();
        assert_eq!(budget.charge_copy(&nested(10), MAX_TYPE_DEPTH - 9), Ok(()));
        assert_eq!(
            budget.charge_copy(&nested(10), MAX_TYPE_DEPTH - 8),
            Err(TypeTooLarge::Depth)
        );
        let mut budget = limits.budget();
        assert_eq!(budget.charge_copy(&nodes(MAX_TYPE_NODES), 1), Ok(()));
        assert_eq!(budget.charge(1), Err(TypeTooLarge::Nodes));
    }

    #[test]
    fn the_latch_keeps_the_first_failure_until_taken() {
        let limits = TypeLimits::default();
        assert!(!limits.limit_reached());
        assert_eq!(limits.type_or_error(Err(TypeTooLarge::Depth)), Type::Error);
        assert_eq!(limits.ok_or_record::<()>(Err(TypeTooLarge::Nodes)), None);
        assert_eq!(limits.type_or_error(Ok(Type::Number)), Type::Number);
        assert!(limits.limit_reached());
        assert_eq!(limits.take(), Err(TypeTooLarge::Depth));
        assert_eq!(limits.take(), Ok(()));
        assert!(!limits.limit_reached());
    }

    #[test]
    fn check_rejects_an_intersection_of_fewer_than_two_members() {
        for members in [Vec::new(), vec![Type::String]] {
            let ty = Type::Array(Box::new(Type::Intersection(members)));
            assert_eq!(check(&ty), Err(TypeTooLarge::InvalidIntersection));
        }
        let pair = Type::intersection(vec![Type::TypeVar("T".into()), Type::TypeVar("U".into())]);
        assert!(check(&pair).is_ok());
    }

    #[test]
    fn map_children_rebuilds_every_variant_unchanged() {
        let pattern = |prefix: &str| Type::TemplateLiteral {
            parts: vec![prefix.into(), String::new()],
            substitutions: vec![Type::String],
        };
        let object = Type::Object {
            more_indexes: vec![
                crate::IndexSignature {
                    string_keyof_includes_number: true,
                    key: Box::new(pattern("a")),
                    value: Box::new(Type::Number),
                    readonly: false,
                },
                crate::IndexSignature {
                    string_keyof_includes_number: true,
                    key: Box::new(pattern("b")),
                    value: Box::new(Type::Null),
                    readonly: false,
                },
            ],
            fields: BTreeMap::from([("f".into(), ObjectField::required(Type::String))]),
            index: Some(crate::IndexSignature {
                string_keyof_includes_number: false,
                key: Box::new(crate::Type::String),
                value: Box::new(Type::Boolean),
                readonly: true,
            }),
        };
        let function = Type::Function {
            generics: crate::GenericParameters {
                names: vec!["T".into(), "U".into()],
                constraints: Box::new(BTreeMap::from([("T".into(), Type::String)])),
                defaults: Box::new(BTreeMap::from([
                    ("T".into(), Type::StringLiteral("a".into())),
                    ("U".into(), Type::TypeVar("T".into())),
                ])),
            },
            params: vec![Type::Number, object.clone()],
            ret: Box::new(Type::Void),
            predicate: Some(Box::new(crate::TypePredicate {
                parameter_index: 0,
                asserted_type: Type::Number,
                kind: crate::PredicateKind::Guard,
                subject: crate::PredicateSubject::Parameter,
            })),
            has_rest: true,
            optional: 0,
        };
        let package = crate::Package("main".into());
        let mangled = crate::mangle::prelude("Thing");
        let ty = Type::Tuple(
            vec![
                function,
                Type::TemplateLiteral {
                    parts: vec!["id_".into(), String::new()],
                    substitutions: vec![Type::String],
                },
                Type::Readonly(Box::new(Type::Array(Box::new(Type::Number)))),
                Type::union(vec![Type::Null, Type::String]),
                Type::Refined {
                    original: Box::new(Type::TypeVar("T".into())),
                    ty: Box::new(Type::Number),
                },
                Type::interface_ref(package.clone(), "I", mangled.clone(), vec![Type::Number]),
                Type::class_ref(package.clone(), "C", mangled.clone(), vec![Type::String]),
                Type::alias_ref(package.clone(), "R", mangled.clone(), vec![Type::Null]),
                Type::alias_ty(package, "A", mangled, vec![Type::Number], Box::new(object)),
                Type::Mapped {
                    key: "K".into(),
                    constraint: Box::new(Type::KeyOf(Box::new(Type::TypeVar("T".into())))),
                    name: Some(Box::new(Type::TypeVar("K".into()))),
                    template: Box::new(Type::indexed_access(
                        Type::TypeVar("T".into()),
                        Type::TypeVar("K".into()),
                    )),
                    optional: crate::types::MappedModifier::Add,
                    readonly: crate::types::MappedModifier::Remove,
                },
                Type::Conditional {
                    check: Box::new(Type::TypeVar("T".into())),
                    extends: Box::new(Type::Array(Box::new(Type::TypeVar("U".into())))),
                    infers: vec!["U".into()],
                    infer_constraints: vec![Some(Type::String)],
                    true_ty: Box::new(Type::TypeVar("U".into())),
                    false_ty: Box::new(Type::Never),
                },
                Type::intersection(vec![Type::TypeVar("U".into()), Type::TypeVar("T".into())]),
                Type::Tuple(crate::types::TupleType {
                    elements: vec![Type::String, Type::Boolean],
                    optional: 0,
                    variadic: Some(crate::types::Variadic {
                        at: 1,
                        ty: Box::new(Type::TypeVar("U".into())),
                    }),
                }),
            ]
            .into(),
        );
        let mut visited = 0;
        for_each_child(&ty, |_| visited += 1);
        assert_eq!(visited, 13);
        check_type_child_order(&ty);
        let rebuilt = map_children(&ty, |child| {
            map_children(child, |grandchild| Ok::<_, ()>(grandchild.clone()))
        });
        assert_eq!(rebuilt, Ok(ty));
    }

    #[test]
    fn conditional_infer_constraints_round_trip_and_substitute() {
        let conditional = |infer_constraints: Vec<Option<Type>>| Type::Conditional {
            check: Box::new(Type::TypeVar("T".into())),
            extends: Box::new(Type::Array(Box::new(Type::TypeVar("U".into())))),
            infers: vec!["U".into()],
            infer_constraints,
            true_ty: Box::new(Type::TypeVar("U".into())),
            false_ty: Box::new(Type::Never),
        };
        let bare = serde_json::to_value(conditional(Vec::new())).unwrap();
        assert!(!bare.to_string().contains("infer_constraints"));
        let constrained = conditional(vec![Some(Type::TypeVar("T".into()))]);
        let json = serde_json::to_string(&constrained).unwrap();
        assert_eq!(serde_json::from_str::<Type>(&json).unwrap(), constrained);
        // The constraint names a type parameter in scope, so substitution
        // reaches it, while the conditional's own `infer` name stays bound.
        let substituted =
            substitute_type_vars(&constrained, &|name| (name == "T").then_some(Type::String));
        let Type::Conditional {
            check,
            infer_constraints,
            ..
        } = substituted
        else {
            panic!("a conditional stays a conditional");
        };
        assert_eq!(*check, Type::String);
        assert_eq!(infer_constraints, vec![Some(Type::String)]);
    }

    fn check_type_child_order(ty: &Type) {
        let mut expected = Vec::new();
        for_each_child(ty, |child| expected.push(child));
        assert_eq!(child_count(ty), expected.len());
        expected.reverse();
        let actual: Vec<_> = TypeChildren::new(ty).collect();
        assert_eq!(actual, expected);
        for child in actual {
            check_type_child_order(child);
        }
    }

    #[test]
    fn substitute_type_vars_normalizes_variadic_tuples() {
        let spread_u = Type::Tuple(crate::types::TupleType {
            elements: vec![],
            optional: 0,
            variadic: Some(crate::types::Variadic {
                at: 0,
                ty: Box::new(Type::TypeVar("U".into())),
            }),
        });
        let wrapped_u = Type::Tuple(crate::types::TupleType {
            elements: vec![Type::String, Type::Boolean],
            optional: 0,
            variadic: Some(crate::types::Variadic {
                at: 1,
                ty: Box::new(Type::TypeVar("U".into())),
            }),
        });
        let num_arr = Type::Array(Box::new(Type::Number));
        assert_eq!(
            substitute_type_vars(&spread_u, &|name| (name == "U").then(|| num_arr.clone())),
            num_arr
        );
        let pair = Type::Tuple(vec![Type::Number, Type::String].into());
        assert_eq!(
            substitute_type_vars(&spread_u, &|name| (name == "U").then(|| pair.clone())),
            pair
        );
        assert_eq!(
            substitute_type_vars(&wrapped_u, &|name| (name == "U").then(|| pair.clone())),
            Type::Tuple(vec![Type::String, Type::Number, Type::String, Type::Boolean].into())
        );
    }

    #[test]
    fn generic_function_defaults_measure_free_vars_and_avoid_capture() {
        // `Outer` appears only in `defaults`, isolating free-var collection and
        // capture-avoidance triggering from params and return types.
        let fn_ty = Type::Function {
            generics: crate::GenericParameters {
                names: vec!["T".into(), "U".into()],
                constraints: Box::default(),
                defaults: Box::new(BTreeMap::from([
                    ("T".into(), Type::TypeVar("Outer".into())),
                    ("U".into(), Type::TypeVar("T".into())),
                ])),
            },
            params: vec![Type::TypeVar("T".into()), Type::TypeVar("U".into())],
            optional: 0,
            ret: Box::new(Type::TypeVar("U".into())),
            predicate: None,
            has_rest: false,
        };
        assert_eq!(
            free_type_vars(&fn_ty),
            std::collections::BTreeSet::from(["Outer".to_string()])
        );
        // Substituting Outer -> T must rename bound T (including in U's default)
        // so the substituted T is not captured.
        let substituted = substitute_type_vars(&fn_ty, &|name| {
            (name == "Outer").then(|| Type::TypeVar("T".into()))
        });
        assert_eq!(
            substituted.to_string(),
            "<T_1 = T, U = T_1>(arg0: T_1, arg1: U) => U"
        );
        // Shadowing: substituting an outer `T` leaves bound `T` in `U = T` alone.
        let shadowed = substitute_type_vars(&fn_ty, &|name| (name == "T").then_some(Type::Number));
        assert_eq!(shadowed, fn_ty);
        // A `T_1` used only in defaults forces `rename_capturing_binders` to pick `T_2`.
        let collision = Type::Function {
            generics: crate::GenericParameters {
                names: vec!["T".into(), "U".into()],
                constraints: Box::default(),
                defaults: Box::new(BTreeMap::from([
                    ("T".into(), Type::TypeVar("Outer".into())),
                    ("U".into(), Type::TypeVar("T_1".into())),
                ])),
            },
            params: vec![Type::TypeVar("T".into())],
            optional: 0,
            ret: Box::new(Type::TypeVar("T".into())),
            predicate: None,
            has_rest: false,
        };
        let avoided = substitute_type_vars(&collision, &|name| {
            (name == "Outer").then(|| Type::TypeVar("T".into()))
        });
        assert_eq!(avoided.to_string(), "<T_2 = T, U = T_1>(arg0: T_2) => T_2");
        // An orphaned `"T_1"` key in `defaults` also blocks `T_1`, so `T`
        // renames to `T_2` without colliding on map collection.
        let orphan_key = Type::Function {
            generics: crate::GenericParameters {
                names: vec!["T".into()],
                constraints: Box::default(),
                defaults: Box::new(BTreeMap::from([
                    ("T".into(), Type::TypeVar("Outer".into())),
                    ("T_1".into(), Type::Number),
                ])),
            },
            params: vec![Type::TypeVar("T".into())],
            optional: 0,
            ret: Box::new(Type::TypeVar("T".into())),
            predicate: None,
            has_rest: false,
        };
        let orphan_avoided = substitute_type_vars(&orphan_key, &|name| {
            (name == "Outer").then(|| Type::TypeVar("T".into()))
        });
        assert_eq!(orphan_avoided.to_string(), "<T_2 = T>(arg0: T_2) => T_2");
        let Type::Function { generics, .. } = orphan_avoided else {
            panic!("function type");
        };
        assert_eq!(
            generics.defaults.get("T_2"),
            Some(&Type::TypeVar("T".into()))
        );
        assert_eq!(generics.defaults.get("T_1"), Some(&Type::Number));
        let extent = measure(&fn_ty, MAX_TYPE_NODES, MAX_TYPE_DEPTH).unwrap();
        // Function + 2 params + ret + 2 defaults = 6 nodes, depth 2.
        assert_eq!(extent, TypeExtent { nodes: 6, depth: 2 });
    }

    #[test]
    fn substitute_type_vars_preserves_this_predicate_subject() {
        let func = Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(Type::Boolean),
            predicate: Some(Box::new(crate::TypePredicate {
                parameter_index: 0,
                asserted_type: Type::TypeVar("T".into()),
                kind: crate::PredicateKind::Guard,
                subject: crate::PredicateSubject::This,
            })),
            has_rest: false,
            optional: 0,
        };
        let substituted =
            substitute_type_vars(&func, &|name| (name == "T").then_some(Type::String));
        let Type::Function {
            predicate: Some(predicate),
            ..
        } = substituted
        else {
            panic!("expected function with predicate");
        };
        assert_eq!(predicate.subject, crate::PredicateSubject::This);
        assert_eq!(predicate.asserted_type, Type::String);
        assert_eq!(predicate.kind, crate::PredicateKind::Guard);
    }
}
