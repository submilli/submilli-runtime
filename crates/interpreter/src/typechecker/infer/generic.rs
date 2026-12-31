//! Generic inference — body walks for generic and non-generic function decls,
//! call-site type-param unification, and the GP→TypeVar erasure pass.
//!
//! Invariant: `GenericParam`s are allocated in `infer_functions` and live only
//! inside `scopes`/`current_return` during the body walk. Downstream passes
//! (PackageDeclaration, codegen) see only `TypeVar`s.

use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;

use std::collections::BTreeMap;

use crate::{
    ExprId, ExprKind, Ident, MethodSig, Span, StmtKind, Type, TypeAnnotation, TypedExprKind,
    TypedParam, TypedStmt, TypedStmtKind, ValueKind,
};

use super::{Inferer, type_limit_at};
use crate::type_size::{TypeBudget, TypeLimits, TypeTooLarge, map_children};
use crate::typechecker::type_param_substitution::{CloseMatch, TypeParamSubstitution, UnifyError};

/// Number of leading type parameters that must be supplied before trailing
/// defaults can fill the rest.
pub(super) fn required_type_argument_count(generics: &crate::GenericParameters) -> usize {
    generics
        .names
        .iter()
        .rposition(|param| !generics.defaults.contains_key(param))
        .map_or(0, |index| index + 1)
}

/// What a receiver-less generic call is calling. Only diagnostics differ: a
/// constructor has to be described as one, because `function Box<T>(…)` is not
/// a form anyone can write and `Box<string>(…)` without `new` is two more
/// errors.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum GenericCallee {
    Function,
    Constructor,
    /// A value of a generic function type, already inferred: the call is a
    /// `CallClosure` that binds its type arguments for the call.
    Value(ExprId),
}

impl GenericCallee {
    /// How the diagnostic names the thing being called.
    fn subject(self, name: &str, generics: &[String]) -> String {
        match self {
            Self::Function | Self::Value(_) => format!("`{name}`"),
            Self::Constructor if generics.is_empty() => format!("constructor of `{name}`"),
            Self::Constructor => {
                format!("constructor of `{name}<{}>`", generics.join(", "))
            }
        }
    }

    /// The "add an explicit type argument" hint, in a form that compiles: every
    /// parameter has to be listed, not just the ones inference failed on, or
    /// following the hint trades this error for an arity error.
    fn explicit_arg_hint(
        self,
        name: &str,
        generics: &[String],
        sub: &crate::typechecker::type_param_substitution::TypeParamSubstitution,
        limits: &TypeLimits,
    ) -> String {
        let args = generics
            .iter()
            .map(|g| {
                // Leave an uninferable parameter as its own name for the
                // caller to replace; show the ones inference did settle. One
                // too large to build is left for the caller too.
                match sub.apply(&Type::TypeVar(g.clone()), limits) {
                    Ok(Type::TypeVar(n)) if n == g[..] => g.clone(),
                    Ok(resolved) => resolved.to_string(),
                    Err(exceeded) => {
                        limits.record(exceeded);
                        g.clone()
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        match self {
            Self::Function | Self::Value(_) => {
                format!("add an explicit type argument: `{name}<{args}>(…)`")
            }
            Self::Constructor => {
                format!("add an explicit type argument: `new {name}<{args}>(…)`")
            }
        }
    }
}

use super::format_signature::SignatureKind;
use crate::Param;

type CallSpreadSources = Vec<crate::TypedArrayElement>;

struct InferredCallArguments {
    typed: Vec<ExprId>,
    checks: Vec<ArgumentCheck>,
    spread_sources: Option<CallSpreadSources>,
    authored: Option<CallSpreadSources>,
    /// Contextual callback defaults are not inference candidates. Keep the
    /// chosen types so a subsequent replacement is validated normally.
    constraint_defaults: BTreeMap<String, Type>,
}

/// Replaces each `TypeVar` bound in `bindings` with its binding, once: unlike
/// [`TypeParamSubstitution::apply`] it does not chase variables inside a
/// binding. Fails, without building the rest, once the result passes a type
/// limit.
///
/// [`TypeParamSubstitution::apply`]: crate::typechecker::type_param_substitution::TypeParamSubstitution::apply
pub(crate) fn substitute_typevars(
    ty: &Type,
    bindings: &BTreeMap<String, Type>,
    limits: &TypeLimits,
) -> Result<Type, TypeTooLarge> {
    substitute_at(ty, bindings, 1, &mut limits.budget())
}

/// [`substitute_typevars`] where the caller cannot return an error: a type past
/// a limit is recorded in `limits` and comes back as `Type::Error`.
pub(super) fn substitute_or_record(
    ty: &Type,
    bindings: &BTreeMap<String, Type>,
    limits: &TypeLimits,
) -> Type {
    limits.type_or_error(substitute_typevars(ty, bindings, limits))
}

fn substitute_at(
    ty: &Type,
    bindings: &BTreeMap<String, Type>,
    depth: u32,
    budget: &mut TypeBudget<'_>,
) -> Result<Type, TypeTooLarge> {
    if let Type::TypeVar(name) = ty
        && let Some(bound) = bindings.get(name)
    {
        budget.charge_copy(bound, depth)?;
        return Ok(bound.clone());
    }
    // A generic function type's own type parameter that a substituted value
    // names is renamed first, so the value isn't captured.
    if let Type::Function { generics, .. } = ty
        && !generics.is_empty()
    {
        let avoid: std::collections::BTreeSet<String> = crate::type_size::free_type_vars(ty)
            .iter()
            .filter_map(|name| bindings.get(name))
            .flat_map(crate::type_size::free_type_vars)
            .collect();
        if generics.names.iter().any(|name| avoid.contains(name)) {
            let renamed = crate::type_size::rename_capturing_binders(ty, &avoid);
            return substitute_at(&renamed, bindings, depth, budget);
        }
    }
    // A generic function type's own type parameters shadow outer bindings.
    if let Type::Function { generics, .. } = ty
        && generics
            .names
            .iter()
            .any(|name| bindings.contains_key(name))
    {
        let mut inner = bindings.clone();
        for name in &generics.names {
            inner.remove(name);
        }
        budget.charge(depth)?;
        let child = depth.saturating_add(1);
        return map_children(ty, |child_ty| {
            substitute_at(child_ty, &inner, child, budget)
        });
    }
    budget.charge(depth)?;
    let child = depth.saturating_add(1);
    let result = map_children(ty, |inner| substitute_at(inner, bindings, child, budget))?;
    let result = crate::type_size::normalize_tuple(result, budget)?;
    crate::property_keys::normalize_template(result, budget)
}

/// `ty` with the `GenericParam`s whose ids `listed` names turned back into
/// the signature-form `TypeVar`s it gives them; every other type is kept.
pub(super) fn erase_listed_generic_params(ty: &Type, listed: &BTreeMap<u32, String>) -> Type {
    match ty {
        Type::GenericParam { id, .. } => match listed.get(id) {
            Some(name) => Type::TypeVar(name.clone()),
            None => ty.clone(),
        },
        Type::Function { generics, .. }
            if !generics.is_empty()
                && generics
                    .names
                    .iter()
                    .any(|name| listed.values().any(|erased| erased == name)) =>
        {
            let avoid: std::collections::BTreeSet<String> = listed.values().cloned().collect();
            let renamed = crate::type_size::rename_capturing_binders(ty, &avoid);
            crate::type_size::map_children_infallible(&renamed, |child| {
                erase_listed_generic_params(child, listed)
            })
        }
        _ => crate::type_size::map_children_infallible(ty, |child| {
            erase_listed_generic_params(child, listed)
        }),
    }
}

/// The function type `expected` asks for: itself, or the one function
/// member of a union (`F | undefined`).
fn sole_function_type(expected: &Type) -> Option<Type> {
    match expected.peel() {
        function @ Type::Function { .. } => Some(function.clone()),
        Type::Union(members) => {
            let mut functions = members
                .iter()
                .filter(|member| matches!(member.peel(), Type::Function { .. }));
            let only = functions.next()?;
            functions.next().is_none().then(|| only.peel().clone())
        }
        _ => None,
    }
}

/// Whether `ty` mentions a `TypeVar` that no function type inside it binds:
/// an inference variable of an enclosing generic call.
pub(super) fn has_free_type_vars(ty: &Type) -> bool {
    let mut pending = vec![(ty, Vec::<&str>::new())];
    while let Some((ty, bound)) = pending.pop() {
        match ty {
            Type::TypeVar(name) if !bound.contains(&name.as_str()) => return true,
            Type::Function { generics, .. } if !generics.is_empty() => {
                let mut inner = bound.clone();
                inner.extend(generics.iter().map(String::as_str));
                crate::type_size::for_each_child(ty, |child| {
                    pending.push((child, inner.clone()));
                });
            }
            _ => crate::type_size::for_each_child(ty, |child| {
                pending.push((child, bound.clone()));
            }),
        }
    }
    false
}

pub(super) fn erase_generic_params(ty: &Type) -> Type {
    match ty {
        Type::TemplateLiteral {
            parts,
            substitutions,
        } => Type::TemplateLiteral {
            parts: parts.clone(),
            substitutions: substitutions.iter().map(erase_generic_params).collect(),
        },
        Type::Refined { original, ty } => Type::Refined {
            original: Box::new(erase_generic_params(original)),
            ty: Box::new(erase_generic_params(ty)),
        },
        Type::GenericParam { name, .. } => Type::TypeVar(name.clone()),
        Type::KeyOf(_)
        | Type::IndexedAccess { .. }
        | Type::Mapped { .. }
        | Type::Conditional { .. }
        | Type::Intersection(_) => {
            crate::type_size::map_children_infallible(ty, erase_generic_params)
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => Type::Object {
            more_indexes: more_indexes
                .iter()
                .map(|i| i.map_types(erase_generic_params))
                .collect(),
            index: index.as_ref().map(|i| i.map_types(erase_generic_params)),
            fields: fields
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        crate::ObjectField {
                            ty: erase_generic_params(&v.ty),
                            optional: v.optional,
                            readonly: v.readonly,
                            method: v.method,
                        },
                    )
                })
                .collect(),
        },
        Type::Array(elem) => Type::Array(Box::new(erase_generic_params(elem))),
        Type::Readonly(inner) => Type::Readonly(Box::new(erase_generic_params(inner))),
        Type::Tuple(elements) => Type::Tuple(elements.map(erase_generic_params)),
        Type::Function { generics, .. } if !generics.is_empty() => {
            let avoid = collect_generic_param_names(ty);
            if generics.names.iter().any(|name| avoid.contains(name)) {
                let renamed = crate::type_size::rename_capturing_binders(ty, &avoid);
                return crate::type_size::map_children_infallible(&renamed, erase_generic_params);
            }
            crate::type_size::map_children_infallible(ty, erase_generic_params)
        }
        Type::Function { .. } => {
            crate::type_size::map_children_infallible(ty, erase_generic_params)
        }
        Type::InterfaceRef {
            mangled,
            package,
            name,
            args,
        } => Type::InterfaceRef {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: args.iter().map(erase_generic_params).collect(),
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
            args: args.iter().map(erase_generic_params).collect(),
        },
        Type::Union(members) => Type::union(members.iter().map(erase_generic_params).collect()),
        Type::Alias {
            mangled,
            package,
            name,
            args,
            ty: inner,
        } => Type::Alias {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: args.iter().map(erase_generic_params).collect(),
            ty: Box::new(erase_generic_params(inner)),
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
            args: args.iter().map(erase_generic_params).collect(),
        },
        Type::TypeVar(_)
        | Type::Number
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
        | Type::NumberEnum { .. }
        | Type::StringEnum { .. } => ty.clone(),
    }
}

fn collect_generic_param_names(ty: &Type) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    let mut pending = vec![ty];
    while let Some(node) = pending.pop() {
        if let Type::GenericParam { name, .. } = node {
            names.insert(name.clone());
        }
        crate::type_size::for_each_child(node, |child| pending.push(child));
    }
    names
}

/// Erase a typed expression's own type *and* every type embedded in its kind.
///
/// The node's `ty` is not the only spelling that escapes: an object literal's
/// field types become the key the shape collector and codegen agree on, a
/// closure's parameter types become its signature, and so on. Leaving those as
/// `GenericParam` while the node's `ty` says `TypeVar` produces two spellings
/// of one shape, and codegen then fails to find what it registered.
pub(super) fn erase_generic_params_in_expr(expr: &mut crate::TypedExpr) {
    expr.ty = erase_generic_params(&expr.ty);
    match &mut expr.kind {
        TypedExprKind::ObjectLiteral { fields, .. } => {
            for f in fields {
                f.ty = erase_generic_params(&f.ty);
            }
        }
        TypedExprKind::ArrayLiteral { element_ty, .. } => {
            *element_ty = erase_generic_params(element_ty);
        }
        TypedExprKind::TupleLiteral { element_types, .. } => {
            for t in element_types {
                *t = erase_generic_params(t);
            }
        }
        TypedExprKind::Closure {
            params,
            return_type,
            captured,
            ..
        } => {
            for p in params {
                p.ty = erase_generic_params(&p.ty);
            }
            *return_type = erase_generic_params(return_type);
            for c in captured {
                c.ty = erase_generic_params(&c.ty);
            }
        }
        TypedExprKind::GenericCall {
            type_args,
            return_cast,
            ..
        } => {
            for arg in type_args {
                *arg = erase_generic_params(arg);
            }
            if let Some(t) = return_cast {
                *t = erase_generic_params(t);
            }
        }
        TypedExprKind::GenericMethodCall {
            type_args,
            return_cast,
            ..
        } => {
            for arg in type_args {
                *arg = erase_generic_params(arg);
            }
            if let Some(t) = return_cast {
                *t = erase_generic_params(t);
            }
        }
        TypedExprKind::SuperMethodCall { type_args, .. } => {
            for arg in type_args {
                *arg = erase_generic_params(arg);
            }
        }
        TypedExprKind::InstanceOf { class, .. } => {
            *class = erase_generic_params(class);
        }
        TypedExprKind::Cast { target_ty, .. } => {
            *target_ty = erase_generic_params(target_ty);
        }
        TypedExprKind::OptionalChain { parts, .. } => {
            for part in parts {
                part.set_result_ty(erase_generic_params(part.result_ty()));
                if let crate::TypedChainPart::Call {
                    union_signature: Some(signature),
                    ..
                } = part
                {
                    *signature = erase_generic_params(signature);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn erase_generic_params_in_stmt(stmt: &mut TypedStmt) {
    match &mut stmt.kind {
        TypedStmtKind::Let { ty, .. } | TypedStmtKind::Const { ty, .. } => {
            *ty = erase_generic_params(ty);
        }
        _ => {}
    }
}

/// True when a generic wrapper's declared return lowers to the universal
/// `(ref null $Object)` slot, so the substituted call result must be cast
/// back to its concrete shape at the call boundary. Covers a bare `T`, an
/// erased union (`T | null` and friends), and `unknown` — mirrors the
/// `needs_box` shape used for the non-generic-method return path. Unions
/// of number or boolean literals (`1 | 2`) stay unboxed `f64`/`i32`.
fn return_erases_to_object_slot(ret: &Type) -> bool {
    ret.lowers_to_erased_slot() || matches!(ret.peel(), Type::Unknown) || ret.is_boxed_union()
}

impl Inferer<'_> {
    fn resolve_call_type_argument(
        &mut self,
        annot: &TypeAnnotation,
        subject: &str,
    ) -> Result<Type, CompilerFailure> {
        let resolved = self.resolve_type_in_flow(annot)?;
        if let Some(offender) = super::value_operand::valueless_within_type_argument(&resolved) {
            let offender = offender.clone();
            self.error(
                annot.span,
                format!(
                    "`{offender}` cannot be used as a type argument to {subject} — use a value type"
                ),
            );
            return Ok(Type::Error);
        }
        Ok(resolved)
    }

    /// Structural retry for unification: when a direct param/arg unify fails
    /// and the param (or a union member of it) is an interface, bind its type
    /// params by unifying member signatures against the arg's own interface
    /// form. The structural counterpart of nominal arg unification — keyed on
    /// [`Type::interface_routing`], never on interface names.
    fn structural_member_unify(
        &mut self,
        sub: &mut crate::typechecker::type_param_substitution::TypeParamSubstitution,
        param_ty: &Type,
        arg_ty: &Type,
    ) -> bool {
        let members: Vec<Type> = match param_ty.peel() {
            Type::Union(ms) => ms.clone(),
            other => vec![other.clone()],
        };
        let Some((ma, _pa, na, aa)) = arg_ty.interface_routing() else {
            return false;
        };
        let Some(actual_form) = self.structural_form(&ma, na, &aa) else {
            return false;
        };
        for member in &members {
            // An object type routes to the `Object` interface, whose members
            // every value has; its own fields are unified directly. A type
            // parameter's binding is not a structural member to fill in.
            if matches!(member.peel(), Type::Object { .. } | Type::TypeVar(_)) {
                continue;
            }
            let Some((me, _pe, ne, ae)) = member.interface_routing() else {
                continue;
            };
            if me == ma {
                continue;
            }
            let Some(expected_form) = self.structural_form(&me, ne, &ae) else {
                continue;
            };
            let resolver = self.resolver();
            let expected_call =
                resolver.interface_signature(&me, ne, &ae, super::assignable::Signature::Call);
            if expected_form.is_empty() && expected_call.is_none() {
                continue;
            }
            let actual_call =
                resolver.interface_signature(&ma, na, &aa, super::assignable::Signature::Call);
            let snapshot = sub.clone();
            let call_fits = match (&expected_call, &actual_call) {
                (None, _) => true,
                (Some(expected), Some(actual)) => sub.unify(expected, actual, resolver).is_ok(),
                (Some(_), None) => false,
            };
            let all = call_fits
                && expected_form.iter().all(|(name, exp)| {
                    actual_form
                        .get(name)
                        .is_some_and(|act| sub.unify(&exp.ty, &act.ty, resolver).is_ok())
                });
            if all {
                return true;
            }
            *sub = snapshot;
        }
        false
    }
    pub(super) fn infer_functions(&mut self) -> Result<(), CompilerFailure> {
        let top_level: Vec<_> = self.ast.top_level.clone();
        for stmt_id in top_level {
            let stmt = self
                .ast
                .try_stmt(stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            let span = stmt.span;
            let StmtKind::Function {
                name,
                params,
                body,
                doc,
                ..
            } = stmt.kind
            else {
                continue;
            };
            let (generic_names, sig_param_types, sig_ret_type, sig_param_defaults): (
                crate::GenericParameters,
                Vec<Type>,
                Type,
                Vec<Option<crate::DefaultValue>>,
            ) = match self.top_symbols.get(&name.name) {
                Some(entry) => match &entry.kind {
                    ValueKind::Function {
                        generics,
                        params,
                        ret,
                        ..
                    } => (
                        generics.clone(),
                        params.iter().map(|p| p.ty.clone()).collect(),
                        ret.clone(),
                        params.iter().map(|p| p.default.clone()).collect(),
                    ),
                    _ => (
                        crate::GenericParameters::default(),
                        vec![Type::Error; params.len()],
                        Type::Error,
                        vec![None; params.len()],
                    ),
                },
                None => (
                    crate::GenericParameters::default(),
                    vec![Type::Error; params.len()],
                    Type::Error,
                    vec![None; params.len()],
                ),
            };
            let resolved_predicate = match self.top_symbols.get(&name.name) {
                Some(entry) => match &entry.kind {
                    ValueKind::Function { type_predicate, .. } => type_predicate.clone(),
                    _ => None,
                },
                None => None,
            };
            let body_instantiation = self.push_body_generics(generic_names.clone())?;
            let body_param_types: Vec<Type> = sig_param_types
                .iter()
                .map(|t| substitute_typevars(t, &body_instantiation, &self.type_limits))
                .collect::<Result<_, _>>()
                .map_err(type_limit_at(name.span))?;
            let body_ret_type =
                substitute_typevars(&sig_ret_type, &body_instantiation, &self.type_limits)
                    .map_err(type_limit_at(name.span))?;
            // typed_params stores signature TypeVars, not body GPs — GPs must
            // not escape the body; PackageDeclaration and codegen read these externally.
            let typed_params: Vec<TypedParam> = params
                .iter()
                .zip(sig_param_types.iter())
                .zip(sig_param_defaults.iter())
                .map(|((p, ty), default)| TypedParam {
                    name: p.name.clone(),
                    ty: ty.clone(),
                    boxed: false,
                    rest: p.rest,
                    optional: p.is_omittable(),
                    default: default.clone(),
                })
                .collect();
            let stored_return = sig_ret_type.clone();
            self.scopes.push();
            let prev_return = self.current_return.replace(body_ret_type.clone());
            // Reset to `true`: a previous function that ended unreachable would
            // otherwise taint this body's reachability joins, dropping post-if
            // narrowings.
            let prev_reachable = self.enter_body_reachability();
            let prev_predicate = self.current_type_predicate.take();
            if let Some(pred) = &resolved_predicate
                && pred.subject.is_parameter()
            {
                let idx = pred.parameter_index as usize;
                if let Some(param) = params.get(idx) {
                    self.current_type_predicate = Some((pred.clone(), param.name.clone()));
                }
            }
            // Snapshot arena lengths to bound which IDs this body walk allocates —
            // only those need GP erasure.
            let exprs_before = self.typed_ast.exprs_len();
            let stmts_before = self.typed_ast.stmts_len();
            let prologue = self.infer_parameter_defaults(&params, &body_param_types)?;
            let body_id = self
                .infer_body_with_narrowing_boundary(body)?
                .ok_or_else(|| {
                    super::inference_failure("function body is a Block, never a type-only decl")
                })?;
            let body_id = self.prepend_parameter_defaults(prologue, body_id)?;
            self.current_return = prev_return;
            self.current_type_predicate = prev_predicate;
            self.restore_reachability(prev_reachable);
            self.scopes.pop();
            self.pop_body_generics();
            for id in self
                .typed_ast
                .expr_ids()
                .map_err(crate::typechecker::arena_failure)?
                .skip(exprs_before)
            {
                erase_generic_params_in_expr(
                    self.typed_ast
                        .try_expr_mut(id)
                        .map_err(crate::typechecker::arena_failure)?,
                );
            }
            for id in self
                .typed_ast
                .stmt_ids()
                .map_err(crate::typechecker::arena_failure)?
                .skip(stmts_before)
            {
                erase_generic_params_in_stmt(
                    self.typed_ast
                        .try_stmt_mut(id)
                        .map_err(crate::typechecker::arena_failure)?,
                );
            }
            let ret_type = stored_return;
            let mangled_name = self.mangle_top_symbol(&name.name)?;
            self.add_typed_function(crate::TypedFunction {
                name,
                mangled_name,
                generics: generic_names,
                params: typed_params,
                return_type: ret_type,
                type_predicate: resolved_predicate,
                body: body_id,
                doc,
                span,
            })?;
        }

        Ok(())
    }

    /// Generic interface-method dispatch: an overloaded method per signature,
    /// `Array.flatMap` with up to two signatures, any other as declared.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_generic_method_call(
        &mut self,
        typed_receiver: ExprId,
        iface_mangled: crate::MangledName,
        member: crate::Member,
        sig: MethodSig,
        interface_bindings: BTreeMap<String, Type>,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if !sig.overloads.is_empty() {
            return self.infer_overloaded_method_call(
                typed_receiver,
                iface_mangled,
                member,
                sig,
                interface_bindings,
                type_args,
                args,
                expected,
                span,
            );
        }
        if iface_mangled == crate::mangle::prelude("Array")
            && member.key().is_named("flatMap")
            && let Some(returning_arrays) = with_callback_returning_an_array(&sig)
        {
            let callback = args.first().copied();
            return self.infer_flat_map_call(span, callback, sig, returning_arrays, |this, sig| {
                this.infer_plain_generic_method_call(
                    typed_receiver,
                    iface_mangled.clone(),
                    member.clone(),
                    sig,
                    interface_bindings.clone(),
                    type_args.clone(),
                    args.clone(),
                    expected,
                    span,
                )
            });
        }
        self.infer_plain_generic_method_call(
            typed_receiver,
            iface_mangled,
            member,
            sig,
            interface_bindings,
            type_args,
            args,
            expected,
            span,
        )
    }

    /// Infers a `flatMap` call as if its callback could only return a writable
    /// array, and keeps that result when it reports no error. Otherwise the
    /// call is inferred again with the declared `U | readonly U[]`, and that
    /// result stands when it only removes errors. The union says less about
    /// what the callback's literals and generic calls should be, so it is used
    /// only where the array alone is not enough, and an error it reports
    /// somewhere new is less exact than those it replaces.
    fn infer_flat_map_call<R>(
        &mut self,
        span: Span,
        callback: Option<ExprId>,
        declared: MethodSig,
        returning_arrays: MethodSig,
        mut infer: impl FnMut(&mut Self, MethodSig) -> Result<R, CompilerFailure>,
    ) -> Result<R, CompilerFailure> {
        // A call inside one being inferred again keeps what the first time
        // decided, so the work grows with the nesting depth rather than
        // doubling at each level. Any other call may be inferred again with
        // another hint, where the array alone may be enough.
        if self.retried_flat_map_callback.is_some() {
            match self.flat_map_attempts_kept.get(&span) {
                Some(FlatMapAttempt::ReturningArrays) => return infer(self, returning_arrays),
                Some(FlatMapAttempt::Declared) => {
                    return self.retrying_flat_map(callback, |this| infer(this, declared));
                }
                None => {}
            }
        }
        let diagnostics_before = self.diagnostics.len();
        let errors_before = self.error_count();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        let flow = self.copy_flow();
        let first = infer(self, returning_arrays)?;
        let first_errors = self.error_count();
        if first_errors == errors_before {
            return Ok(first);
        }
        let first_diagnostics = self.diagnostics.split_off(diagnostics_before);
        let first_rest_packed =
            std::mem::replace(&mut self.typed_ast.rest_packed_calls, rest_packed_before);
        self.restore_flow(flow);
        let second = self.retrying_flat_map(callback, |this| infer(this, declared))?;
        let only_removes_errors = self.error_count() < first_errors
            && errors(&self.diagnostics[diagnostics_before..]).all(|remaining| {
                errors(&first_diagnostics).any(|first| first.span == remaining.span)
            });
        let kept = if only_removes_errors {
            FlatMapAttempt::Declared
        } else {
            FlatMapAttempt::ReturningArrays
        };
        self.flat_map_attempts_kept.insert(span, kept);
        if only_removes_errors {
            return Ok(second);
        }
        // The flow stays the second attempt's: both make the same writes, and
        // the call has an error either way.
        self.diagnostics.truncate(diagnostics_before);
        self.diagnostics.extend(first_diagnostics);
        self.typed_ast.rest_packed_calls = first_rest_packed;
        Ok(first)
    }

    fn retrying_flat_map<R>(
        &mut self,
        callback: Option<ExprId>,
        infer: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let enclosing = std::mem::replace(&mut self.retried_flat_map_callback, callback);
        let inferred = infer(self);
        self.retried_flat_map_callback = enclosing;
        inferred
    }

    /// Infers a generic method call with exactly the signature given.
    /// Pre-seeds the unification map with the receiver's interface bindings so
    /// interface-level and method-level generics share one map, and method-level
    /// unification won't accidentally rebind them.
    #[allow(clippy::too_many_arguments)]
    fn infer_plain_generic_method_call(
        &mut self,
        typed_receiver: ExprId,
        iface_mangled: crate::MangledName,
        member: crate::Member,
        sig: MethodSig,
        interface_bindings: BTreeMap<String, Type>,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let key = member.key();
        let method_symbol = member.symbol(&iface_mangled);
        let runtime_generic = self.is_runtime_generic_host(&method_symbol);
        // The no-mapper form preserves the source type; the mapped form has
        // an independent result parameter, like TypeScript's two overloads.
        let mut sig = sig;
        if iface_mangled == crate::mangle::prelude("ArrayConstructor")
            && key.is_named("from")
            && args.len() == 1
        {
            sig.generics = crate::GenericParameters::unconstrained(vec!["T".into()]);
            sig.ret = Type::Array(Box::new(Type::TypeVar("T".into())));
            sig.params
                .get_mut(1)
                .ok_or_else(|| super::inference_failure("missing Array.from map parameter"))?
                .ty = Type::Undefined;
        }

        let receiver_ty = self
            .typed_ast
            .try_expr(typed_receiver)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        let array_flat = iface_mangled == crate::mangle::prelude("Array") && key.is_named("flat");
        let mut sub = TypeParamSubstitution::new();
        // `flat<A, D extends number = 1>(this: A, depth?: D)` has a
        // receiver parameter and a type default that MethodSig cannot store.
        // Its return remains an ordinary FlatArray application, evaluated by
        // the shared utility machinery after these bindings are inferred.
        if array_flat && type_args.is_none() {
            sub.insert("A".into(), receiver_ty.clone());
        }
        let errors_at_call = self.error_count();
        // A checked host method is gated and defaulted
        // like a checked host function; see `infer_generic_call`.
        let checked = member.as_named().and_then(|name| {
            crate::stdlib::checked_call::checked_call(&crate::mangle::extend(
                &iface_mangled,
                &name.name,
            ))
        });

        let receiver_bindings: BTreeMap<String, Type> = interface_bindings
            .into_iter()
            .filter(|(name, _)| !sig.generics.names.contains(name))
            .collect();
        for (k, v) in &receiver_bindings {
            sub.insert(k.clone(), v.clone());
        }
        // The receiver instantiates the signature before the call is checked,
        // so a parameter it makes `void` may go unpassed (`Box<void>.put()`), as
        // in tsc. Type arguments the call writes or infers come too late for that.
        let receiver_params: Vec<crate::Param> = sig
            .params
            .iter()
            .map(|param| crate::Param {
                ty: sub.apply_or_record(&param.ty, &self.type_limits),
                ..param.clone()
            })
            .collect();

        if let Some(targs) = &type_args {
            let required = required_type_argument_count(&sig.generics);
            if (targs.len() < required || targs.len() > sig.generics.len())
                && !(array_flat && targs.len() == 1)
            {
                let help = self.format_signature(SignatureKind::Method {
                    receiver_ty: &receiver_ty,
                    member: key,
                    sig: &sig,
                });
                let expected = if required == sig.generics.len() {
                    format!("{}", sig.generics.len())
                } else {
                    format!("{required}-{}", sig.generics.len())
                };
                self.error_with_help(
                    span,
                    ts::type_argument_count(&expected, targs.len()),
                    vec![help],
                );
            }
            let subject = key.describe();
            for (gname, annot) in sig.generics.iter().zip(targs.iter()) {
                let resolved = self.resolve_call_type_argument(annot, &subject)?;
                sub.insert(gname.clone(), resolved);
            }
            if array_flat && targs.len() == 1 {
                sub.insert(
                    "D".into(),
                    Type::NumberLiteral(crate::types::LiteralF64(1.0)),
                );
            } else if targs.len() >= required && targs.len() < sig.generics.len() {
                self.fill_default_type_arguments(&sig.generics, targs.len(), &mut sub, span)?;
            }
        }

        let object_assign =
            iface_mangled == crate::mangle::prelude("ObjectConstructor") && key.is_named("assign");
        // Sources contribute fields to assign's result; its target need not
        // satisfy the context of the completed call.
        if !object_assign && let Some(want) = expected.filter(|want| pins_type_parameters(want)) {
            self.bind_from_expected_result(&mut sub, &sig.ret, want);
        }

        let has_rest = sig.params.last().is_some_and(|p| p.rest);
        let fixed_count = sig.params.iter().take_while(|p| !p.rest).count();
        let max_args = if has_rest {
            usize::MAX
        } else {
            sig.params.len()
        };
        let min_args = super::expr::required_parameter_count(&receiver_params);
        let arity_ok = args.len() >= min_args && args.len() <= max_args;
        if !arity_ok
            && !args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            let help = self.format_signature(SignatureKind::Method {
                receiver_ty: &receiver_ty,
                member: key,
                sig: &sig,
            });
            let msg = super::diagnostics::argument_count_message(
                min_args,
                (!has_rest).then_some(max_args),
                args.len(),
            );
            self.error_with_help(span, msg, vec![help]);
        }

        let rest_elem_ty: Type = if has_rest {
            match &sig
                .params
                .last()
                .ok_or_else(|| super::inference_failure("rest signature has no parameters"))?
                .ty
                .rest_element()
            {
                Some(elem) => Type::clone(elem),
                None => Type::Error,
            }
        } else {
            Type::Error
        };

        let signature_help = |this: &mut Self| {
            this.format_signature(SignatureKind::Method {
                receiver_ty: &receiver_ty,
                member: key,
                sig: &sig,
            })
        };
        let errors_before_args = self.error_count();
        let inferred_generics: &[String] = if type_args.is_some() {
            &[]
        } else {
            &sig.generics
        };
        let InferredCallArguments {
            typed: mut typed_args,
            checks: argument_checks,
            spread_sources,
            authored,
            constraint_defaults,
        } = self.infer_generic_arguments(
            &args,
            &sig.params,
            &sig.ret,
            inferred_generics,
            &sig.generics.constraints,
            &rest_elem_ty,
            &mut sub,
            signature_help,
        )?;
        let expanded_arity_ok = typed_args.len() >= min_args && typed_args.len() <= max_args;
        if !expanded_arity_ok
            && args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
            && self.error_count() == errors_before_args
        {
            self.error(
                span,
                super::diagnostics::argument_count_message(
                    min_args,
                    (!has_rest).then_some(max_args),
                    typed_args.len(),
                ),
            );
        }
        self.bind_from_empty_array_arguments(&mut sub, &argument_checks)?;
        if array_flat && sub.get("D").is_none() {
            // No argument uses D's default; explicit `undefined` supplies no
            // candidate and falls back to the numeric constraint, as in tsc.
            let depth = if typed_args.is_empty() {
                Type::NumberLiteral(crate::types::LiteralF64(1.0))
            } else {
                Type::Number
            };
            sub.insert("D".into(), depth);
        }

        let assign_result = if object_assign {
            Some(self.object_assign_result(&typed_args)?)
        } else {
            None
        };

        self.record_generic_authored_arguments(span, authored, &typed_args, sig.params.len())?;
        if expanded_arity_ok && spread_sources.is_none() {
            self.fill_omitted_defaults(&receiver_params, typed_args.len(), span, &mut typed_args)?;
        }
        if expanded_arity_ok && has_rest && spread_sources.is_none() {
            self.pack_rest_tail(fixed_count, rest_elem_ty.clone(), span, &mut typed_args)?;
        }

        let array_from =
            iface_mangled == crate::mangle::prelude("ArrayConstructor") && key.is_named("from");
        let array_from_mapper = array_from && sig.generics.len() == 2;
        let mapper_type = typed_args
            .get(1)
            .map(|id| {
                Ok::<_, crate::compiler_error::CompilerFailure>(
                    self.typed_ast
                        .try_expr(*id)
                        .map_err(crate::typechecker::arena_failure)?
                        .ty
                        .clone(),
                )
            })
            .transpose()?;
        // An array-like `{ length }` has no elements to infer the element type
        // from.
        if array_from
            && let Some(element) = sig.generics.first()
            && sub.get(element).is_none()
        {
            sub.insert(element.clone(), Type::Unknown);
        }
        let array_like = if array_from {
            self.array_like_source(&typed_args)?
        } else {
            None
        };
        if array_from_mapper && array_like.is_some() {
            self.reject_array_like_element_annotation(&typed_args, mapper_type.as_ref())?;
        }
        if array_from_mapper
            && mapper_type
                .as_ref()
                .is_some_and(|ty| ty.peel() == &Type::Undefined)
        {
            let element = sub
                .apply(&Type::TypeVar("T".into()), &self.type_limits)
                .map_err(type_limit_at(span))?;
            sub.insert("U".into(), element);
        }

        bind_unconstrained_union_fallbacks(&mut sub, &sig.generics);
        let close_match_spans = self.check_deferred_close_matches(&mut sub, span);
        self.bind_leftover_type_parameters(
            &mut sub,
            &sig.generics,
            &sig.ret,
            expected,
            errors_before_args,
        );
        if let Some(checked) = &checked
            && self
                .settle_unwritten_checked_type(
                    checked,
                    &mut sub,
                    &sig.generics,
                    errors_at_call,
                    span,
                )?
                .is_err()
        {
            return Ok((TypedExprKind::Null, Type::Error));
        }
        let mut inferred_fallbacks =
            self.bind_uninferred_type_parameters(&mut sub, &sig.generics, &method_symbol, span)?;
        if let Err(unbound) = sub
            .resolve_all(&sig.generics, &self.type_limits)
            .map_err(type_limit_at(span))?
        {
            self.error_with_help(
                span,
                format!(
                    "cannot infer type parameter(s) {} for {}; consider adding an explicit type argument",
                    unbound
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    key.describe(),
                ),
                vec![match key {
                    crate::MemberKey::Named(name) => {
                        format!("add an explicit type argument: `receiver.{name}<T>(…)`")
                    }
                    _ => "add an explicit type argument: `callee<T>(…)`".to_string(),
                }],
            );
        }

        inferred_fallbacks.extend(unchanged_constraint_defaults(&sub, constraint_defaults));
        if type_args.is_none() {
            self.constrain_inferred_arguments(
                &sig.generics,
                &mut sub,
                &mut inferred_fallbacks,
                span,
            )?;
        }
        self.check_generic_constraints(&sig.generics, &sub, &inferred_fallbacks, span)?;
        if array_flat {
            let this_ty = self.instantiate(&sub, &Type::TypeVar("A".into()), span)?;
            if !super::assignable(&receiver_ty, &this_ty, self.resolver()) {
                self.error_with_help(
                    span,
                    ts::this_context_not_assignable(&receiver_ty, &this_ty),
                    vec![format!(
                        "`flat` expects a receiver of type `{this_ty}`, got `{receiver_ty}`"
                    )],
                );
            }
        }
        self.check_arguments_after_inference(&sub, argument_checks, &close_match_spans)?;
        if let Some(sources) = spread_sources {
            let fixed = sig
                .params
                .iter()
                .take(fixed_count)
                .map(|p| self.instantiate(&sub, &super::expr::callable_parameter_type(p), span))
                .collect::<Result<Vec<_>, _>>()?;
            let rest = has_rest
                .then(|| self.instantiate(&sub, &rest_elem_ty, span))
                .transpose()?;
            typed_args = self.collect_call_arguments(&sources, &fixed, rest.as_ref(), span)?;
        }
        if array_from && !array_from_mapper && array_like.is_some() {
            let element = self.instantiate(&sub, &Type::TypeVar("T".into()), span)?;
            self.reject_array_like_element_type(&element, span);
        }
        let mut result_ty = match assign_result {
            Some(ty) => ty,
            None => self.instantiate(&sub, &sig.ret, span)?,
        };
        if array_from_mapper && mapper_type.as_ref().is_some_and(|ty| {
            matches!(ty.peel(), Type::Union(members) if members.iter().any(|member| member.peel() == &Type::Undefined))
        }) {
            result_ty = Type::Array(Box::new(Type::union(vec![
                self.instantiate(&sub, &Type::TypeVar("T".into()), span)?,
                self.instantiate(&sub, &Type::TypeVar("U".into()), span)?,
            ])));
        }
        let type_predicate = match &sig.predicate {
            Some(p) => Some(Box::new(crate::TypePredicate {
                parameter_index: p.parameter_index,
                asserted_type: self.instantiate(&sub, &p.asserted_type, span)?,
                kind: p.kind,
                subject: p.subject,
            })),
            None => None,
        };
        // A program's own generic method is a closure of a generic function
        // type (or a class method), which takes its type arguments by
        // position from each call.
        let program_generic_method =
            !sig.generics.is_empty() && !crate::mangle::is_builtin(&iface_mangled);
        // A checked host method passes its type arguments' descriptors, so
        // they are gated and recorded like a checked function's.
        let runtime_type_args = match &checked {
            Some(checked) => {
                let runtime_type_args: Vec<Type> = sig
                    .generics
                    .iter()
                    .map(|name| self.instantiate(&sub, &Type::TypeVar(name.clone()), span))
                    .collect::<Result<_, _>>()?;
                let Some(checked_ty) = runtime_type_args.first() else {
                    return Err(super::inference_failure(
                        "a checked host method declares its type parameter",
                    )
                    .with_span(span));
                };
                if self
                    .checked_call_gate(checked, checked_ty, type_args.is_some(), span)
                    .is_err()
                {
                    return Ok((TypedExprKind::Null, Type::Error));
                }
                for arg in &runtime_type_args {
                    self.record_runtime_type_test(arg)?;
                }
                runtime_type_args
            }
            None if program_generic_method || runtime_generic => {
                let own: Vec<Type> = sig
                    .generics
                    .iter()
                    .map(|name| self.instantiate(&sub, &Type::TypeVar(name.clone()), span))
                    .collect::<Result<_, _>>()?;
                for arg in &own {
                    self.record_runtime_type_test(arg)?;
                }
                own
            }
            None => Vec::new(),
        };
        self.record_generic_call_arguments(&typed_args, &sig.params, &sig.ret, type_args.is_some());

        // TypeVar params/return need box/cast at the Wasm boundary; composite types use plain MethodCall.
        let any_generic_arg = sig.params.iter().any(|p| p.ty.lowers_to_erased_slot())
            || !runtime_type_args.is_empty();
        // The wrapper erases any TypeVar-mentioning return to `$Object`, so the
        // substituted result needs a cast back to its static shape — not only a
        // bare `V`, but also `V | null` and other erased unions (their object
        // members lower to the narrower `$ObjectShape`).
        let return_needs_cast = return_erases_to_object_slot(&sig.ret);
        if any_generic_arg || return_needs_cast {
            let generic_args: Vec<crate::GenericArgument> = typed_args
                .into_iter()
                .zip(sig.params.iter())
                .map(|(expr, p)| crate::GenericArgument {
                    expr,
                    is_generic: p.ty.lowers_to_erased_slot(),
                })
                .collect();
            let return_cast = if object_assign && result_ty.is_structural_object() {
                // The host validates and returns its object target. Added
                // fields are checked on reads, like native dictionary results.
                Some(Type::any_object())
            } else if return_needs_cast {
                Some(result_ty.clone())
            } else {
                None
            };
            return Ok((
                TypedExprKind::GenericMethodCall {
                    receiver: typed_receiver,
                    iface: iface_mangled,
                    member,
                    type_args: runtime_type_args,
                    args: generic_args,
                    return_cast,
                    type_predicate,
                    private_name: None,
                },
                result_ty,
            ));
        }
        if checked.is_some() && !runtime_type_args.is_empty() {
            return Err(super::inference_failure(
                "a checked host method returns its type parameter",
            )
            .with_span(span));
        }
        // sub carries interface bindings even when the method itself isn't generic.
        Ok((
            TypedExprKind::MethodCall {
                receiver: typed_receiver,
                iface: iface_mangled,
                member,
                args: typed_args,
                type_predicate,
                private_name: None,
            },
            result_ty,
        ))
    }

    /// The lifted signature a generic-call diagnostic shows: a real function
    /// signature, or a class header with its constructor line.
    fn generic_callee_lift(
        &self,
        callee: GenericCallee,
        callee_ident: &Ident,
        generics: &crate::GenericParameters,
        params: &[Param],
        ret: &Type,
    ) -> String {
        match callee {
            GenericCallee::Value(_) => self.format_signature(SignatureKind::Function {
                name: &callee_ident.name,
                predicate: None,
                generics,
                params,
                ret,
                doc: None,
            }),
            GenericCallee::Function => {
                let doc = self.lookup_function_doc(&callee_ident.name);
                self.format_signature(SignatureKind::Function {
                    name: &callee_ident.name,
                    predicate: None,
                    generics,
                    params,
                    ret,
                    doc: doc.as_ref(),
                })
            }
            GenericCallee::Constructor => {
                let header = if generics.is_empty() {
                    callee_ident.name.clone()
                } else {
                    format!("{}<{}>", callee_ident.name, generics.join(", "))
                };
                let rendered: Vec<String> = params
                    .iter()
                    .map(|p| format!("{}: {}", p.name, p.ty))
                    .collect();
                format!("class {header} {{ constructor({}); }}", rendered.join(", "))
            }
        }
    }

    /// Bind the type parameters the arguments left open: from an `unknown`
    /// expected result, which [`pins_type_parameters`] kept out of the
    /// bindings made before the arguments; then, if an argument was reported
    /// wrong (it may be what would have bound one), to `Error`, so the
    /// parameter isn't reported as uninferable too.
    fn bind_leftover_type_parameters(
        &self,
        sub: &mut TypeParamSubstitution,
        generics: &crate::GenericParameters,
        ret: &Type,
        expected: Option<&Type>,
        errors_before_args: usize,
    ) {
        if let Some(want) = expected.filter(|want| !pins_type_parameters(want))
            && generics.constraints.is_empty()
        {
            let _ = sub.unify(ret, &writable_view_for(ret, want), self.resolver());
        }
        if self.error_count() > errors_before_args
            && let Err(exceeded) = bind_remaining(sub, generics, Type::Error, &self.type_limits)
        {
            self.type_limits.record(exceeded);
        }
    }

    /// Bind type parameters from the type a call's result is expected to have,
    /// before its arguments are inferred, as bindings an argument may still
    /// replace (see [`TypeParamSubstitution::mark_from_expected_result`]).
    ///
    /// The expected type is not an argument, so the union members it closely
    /// matches are not checked.
    fn bind_from_expected_result(&self, sub: &mut TypeParamSubstitution, ret: &Type, want: &Type) {
        let before = sub.clone();
        self.bind_from_expected_type(sub, ret, want);
        sub.mark_from_expected_result(&before, &top_level_type_params(ret));
        sub.forget_close_matches_after(before.close_match_count());
    }

    /// Bind type parameters by unifying the result type `ret` with `want`.
    ///
    /// When `want` is a union and the result type is neither a type
    /// variable nor a union (both unify with the whole union), the result is
    /// unified with each member of its own [`ShapeKind`]. The type parameters
    /// bind only if every such member unifies, all to the same bindings;
    /// otherwise nothing binds. `Cmp<T>` expected as `Cmp<P> | null` binds
    /// `T = P`.
    ///
    /// Adopting a partial match would fix the type parameters before the
    /// arguments are seen, although the result could still be assigned to a
    /// member unification can't match, such as a wider object or an interface.
    /// A mismatch is reported later, where the call's result is checked
    /// against the expected type.
    ///
    /// A result spelled as a generic alias (`Completion<T>`), expected as the
    /// same alias (`Completion<Verdict>`), binds argument to argument; when an
    /// argument does not unify, the structural rules above apply instead. A
    /// union flattens the alias into its members (`Completion<Verdict> |
    /// undefined` is `Success<Verdict> | Failure | undefined`), so it binds
    /// nothing here.
    fn bind_from_expected_type(&self, sub: &mut TypeParamSubstitution, ret: &Type, want: &Type) {
        if self.bind_alias_arguments(sub, ret, want) {
            return;
        }
        let want = &writable_view_for(ret, want);
        // A result with several bare type parameters (`A | B`) can't say which
        // of them takes which part of `want`: tsc gives each the whole of it,
        // where pairing members would bind `A` to one literal of a `Mode`.
        if let Type::Union(members) = ret.peel() {
            let bare: Vec<&String> = members
                .iter()
                .filter_map(|member| match member.peel() {
                    Type::TypeVar(name) if sub.is_unbound(name) => Some(name),
                    _ => None,
                })
                .collect();
            if bare.len() > 1 {
                for name in bare {
                    sub.insert(name.clone(), want.clone());
                }
                return;
            }
        }
        let unifies_with_whole_union = matches!(ret.peel(), Type::TypeVar(_) | Type::Union(_));
        let members = match want.peel() {
            Type::Union(members) if !unifies_with_whole_union => members,
            _ => {
                let _ = sub.unify(ret, want, self.resolver());
                return;
            }
        };
        let ret_kind = ShapeKind::of(ret);
        let mut agreed: Option<TypeParamSubstitution> = None;
        for member in members {
            let callable_pair = (matches!(ret.peel(), Type::Function { .. })
                && super::assignable::expand_interface_call_signature(member, self.resolver())
                    .is_some())
                || (matches!(member.peel(), Type::Function { .. })
                    && super::assignable::expand_interface_call_signature(ret, self.resolver())
                        .is_some());
            if !ret_kind.could_be(ShapeKind::of(member)) && !callable_pair {
                continue;
            }
            let mut trial = sub.clone();
            // Inside a retried `flatMap` callback, a call's fresh array is
            // expected as the read-only member of `U | readonly U[]`.
            let member = if self.retried_flat_map_callback.is_some() {
                &writable_view_for(ret, member)
            } else {
                member
            };
            if trial.unify(ret, member, self.resolver()).is_err() {
                return;
            }
            match &agreed {
                Some(bindings) if *bindings != trial => return,
                _ => agreed = Some(trial),
            }
        }
        if let Some(bindings) = agreed {
            *sub = bindings;
        }
    }

    /// Bind `ret`'s alias arguments to `want`'s when both name the same
    /// generic alias. Expanded, the two are unions whose members unify only
    /// one at a time, which would bind nothing. True when both name the same
    /// alias and every argument unified; `sub` changes only then.
    fn bind_alias_arguments(
        &self,
        sub: &mut TypeParamSubstitution,
        ret: &Type,
        want: &Type,
    ) -> bool {
        let Type::AliasRef {
            mangled,
            args: ret_args,
            ..
        } = ret
        else {
            return false;
        };
        let (Type::Alias {
            mangled: want_mangled,
            args: want_args,
            ..
        }
        | Type::AliasRef {
            mangled: want_mangled,
            args: want_args,
            ..
        }) = want
        else {
            return false;
        };
        if mangled != want_mangled || ret_args.len() != want_args.len() {
            return false;
        }
        let mut trial = sub.clone();
        let unified = ret_args
            .iter()
            .zip(want_args)
            .all(|(ret_arg, want_arg)| trial.unify(ret_arg, want_arg, self.resolver()).is_ok());
        if unified {
            *sub = trial;
        }
        unified
    }

    /// Settle a checked host call's `T` that neither a written type argument
    /// nor the expected type bound. A predicate call reads `unknown`,
    /// unchecked: `session.get(key)` keeps its pre-generic
    /// meaning, a read the caller narrows with a runtime-checked `as`. A
    /// schema call is an error naming its text form, the function for the
    /// unchecked answer, unless the call was already reported (a wrong
    /// argument count or argument): that is not reported twice. `Err(())`
    /// means the call is an error.
    pub(super) fn settle_unwritten_checked_type(
        &mut self,
        checked: &crate::stdlib::checked_call::CheckedCall,
        sub: &mut TypeParamSubstitution,
        generics: &[String],
        errors_at_call: usize,
        span: Span,
    ) -> Result<Result<(), ()>, CompilerFailure> {
        let unbound = match sub
            .resolve_all(generics, &self.type_limits)
            .map_err(type_limit_at(span))?
        {
            Err(unbound) if !unbound.is_empty() => unbound,
            _ => return Ok(Ok(())),
        };
        if !checked.sends_schema() {
            for name in unbound {
                sub.insert(name, Type::Unknown);
            }
            return Ok(Ok(()));
        }
        if self.error_count() > errors_at_call {
            return Ok(Err(()));
        }
        self.error_with_help(
            span,
            format!(
                "`{}` needs its type argument: it checks the answer against `T`, and \
                 neither a written type argument nor the expected type supplies it",
                checked.callee
            ),
            vec![format!(
                "write the type you expect — `{}` — or {}",
                checked.example, checked.alternative
            )],
        );
        Ok(Err(()))
    }

    /// Fill trailing omitted type parameters from `generics.defaults`, applying
    /// earlier bindings in `sub` as each default is resolved.
    pub(super) fn fill_default_type_arguments(
        &mut self,
        generics: &crate::GenericParameters,
        provided: usize,
        sub: &mut TypeParamSubstitution,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        for param_name in &generics.names[provided..] {
            let default = generics.defaults.get(param_name).ok_or_else(|| {
                super::inference_failure(
                    "required count ensures every omitted trailing parameter has a default",
                )
            })?;
            let applied = sub
                .apply(default, &self.type_limits)
                .map_err(type_limit_at(span))?;
            let normalized = self.normalize_at(&applied, span)?;
            sub.insert(param_name.clone(), normalized);
        }
        Ok(())
    }

    /// Bind uninferred parameters to their substituted constraints, resolving
    /// dependent bounds before falling back to `unknown` for unbounded ones.
    /// Built-in generics keep reporting them, since tsc gives several of them
    /// `any` instead (`new Map()` is `Map<any, any>`), which a later use may
    /// still resolve here (`new Map().set(k, v)`).
    fn bind_uninferred_type_parameters(
        &self,
        sub: &mut TypeParamSubstitution,
        generics: &crate::GenericParameters,
        declared_by: &crate::MangledName,
        span: Span,
    ) -> Result<Vec<String>, CompilerFailure> {
        // Runtime-generic hosts receive descriptors even for an uninferred
        // type, so they use the same unknown fallback as user generics.
        let runtime_generic = self.is_runtime_generic_host(declared_by);
        if crate::mangle::is_builtin(declared_by) && !runtime_generic {
            return Ok(Vec::new());
        }
        self.bind_constraint_defaults(sub, generics, span)
    }

    pub(super) fn is_runtime_generic_host(&self, symbol: &crate::MangledName) -> bool {
        self.packages_by_name
            .values()
            .any(|defs| defs.runtime_generics.contains(symbol))
    }

    fn bind_constraint_defaults(
        &self,
        sub: &mut TypeParamSubstitution,
        generics: &crate::GenericParameters,
        span: Span,
    ) -> Result<Vec<String>, CompilerFailure> {
        let inferred_fallbacks = sub
            .resolve_all(generics, &self.type_limits)
            .map_err(type_limit_at(span))?
            .err()
            .unwrap_or_default();
        for _ in 0..generics.len() {
            let Err(unbound) = sub
                .resolve_all(generics, &self.type_limits)
                .map_err(type_limit_at(span))?
            else {
                break;
            };
            let mut progressed = false;
            for name in unbound {
                if let Some(bound) = generics.constraints.get(&name) {
                    let bound = sub
                        .apply(bound, &self.type_limits)
                        .map_err(type_limit_at(span))?;
                    if !super::expr::type_contains_type_var(&bound) {
                        let selected = sub
                            .whole_union_fallback(&name)
                            .filter(|candidate| {
                                self.satisfies_generic_constraint(candidate, &bound)
                            })
                            .cloned()
                            .unwrap_or(bound);
                        sub.insert(name, selected);
                        progressed = true;
                    }
                } else {
                    sub.insert(name, Type::Unknown);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        let mut fallback = sub.clone();
        bind_remaining(&mut fallback, generics, Type::Unknown, &self.type_limits)
            .map_err(type_limit_at(span))?;
        if let Err(unbound) = sub
            .resolve_all(generics, &self.type_limits)
            .map_err(type_limit_at(span))?
        {
            for name in unbound {
                let bound = match generics.constraints.get(&name) {
                    Some(bound) => fallback
                        .apply(bound, &self.type_limits)
                        .map_err(type_limit_at(span))?,
                    None => Type::Unknown,
                };
                sub.insert(name, bound);
            }
        }
        Ok(inferred_fallbacks)
    }

    /// Report each union argument member that closely matched a parameter
    /// member while inference ran and fits no member of the parameter now
    /// that it is done, against the member it closely matched, at its
    /// argument (or at the call at `span` when no argument was located).
    /// Returns where each was reported.
    fn check_deferred_close_matches(
        &mut self,
        sub: &mut TypeParamSubstitution,
        span: Span,
    ) -> Vec<Span> {
        let mut reported = Vec::new();
        for close_match in sub.take_close_matches() {
            if sub
                .clone()
                .unify(&close_match.param, &close_match.arg, self.resolver())
                .is_ok()
            {
                continue;
            }
            let error_span = close_match.argument_span.unwrap_or(span);
            let (expected, got) = self.close_match_mismatch(sub, close_match);
            self.error_type_mismatch(
                error_span,
                &expected,
                &got,
                self.render_help_list(self.type_mismatch_help(&expected, &got)),
            );
            reported.push(error_span);
        }
        reported
    }

    /// The types to report a close match under: where the argument departs
    /// from its matched member, or that member as `sub` resolves it when it
    /// does not depart structurally.
    fn close_match_mismatch(
        &self,
        sub: &TypeParamSubstitution,
        close_match: CloseMatch,
    ) -> (Type, Type) {
        match sub.clone().unify(
            &close_match.matched_member,
            &close_match.arg,
            self.resolver(),
        ) {
            Err(UnifyError::Mismatch { expected, got }) => {
                (sub.apply_or_record(&expected, &self.type_limits), got)
            }
            _ => (
                sub.apply_or_record(&close_match.matched_member, &self.type_limits),
                close_match.arg,
            ),
        }
    }

    /// `ty` with `sub` applied, at a call site at `span`.
    fn instantiate(
        &mut self,
        sub: &TypeParamSubstitution,
        ty: &Type,
        span: Span,
    ) -> Result<Type, CompilerFailure> {
        let applied = sub
            .apply(ty, &self.type_limits)
            .map_err(type_limit_at(span))?;
        self.normalize_at(&applied, span)
    }

    /// [`utility_types::normalize`](super::utility_types::normalize), reporting
    /// at `span` each form the instantiation leaves with no evaluation, such
    /// as `Partial<Uint8Array>`.
    pub(super) fn normalize_at(&mut self, ty: &Type, span: Span) -> Result<Type, CompilerFailure> {
        let mut failures = Vec::new();
        let normalized =
            super::utility_types::normalize_reporting(ty, self.resolver(), &mut failures)
                .map_err(type_limit_at(span))?;
        for failure in failures {
            self.error(span, failure);
        }
        Ok(normalized)
    }

    /// Bind type parameters from the annotated parameters of a function
    /// literal whose inference is deferred, so the arguments inferred before
    /// it see them: `reduce((acc: number[], x) => …, [])` types `[]` as
    /// `number[]`. The annotations are resolved again, and any error in them
    /// reported, when the literal itself is inferred.
    fn bind_from_annotated_params(
        &mut self,
        literal: ExprId,
        param_ty: &Type,
        sub: &mut TypeParamSubstitution,
    ) -> Result<(), CompilerFailure> {
        let Some(Type::Function { params, .. }) = function_part(param_ty) else {
            return Ok(());
        };
        let Some(declared_params) = self.function_literal_params(literal)? else {
            return Ok(());
        };
        let diagnostics_before = self.diagnostics.len();
        // An annotation only has to accept what the slot passes, so its
        // closely matched members are not checked.
        let close_matches_before = sub.close_match_count();
        for (declared, param) in declared_params.iter().zip(params) {
            if let Some(annotation) = &declared.ty {
                let annotated = self.resolve_type(annotation)?;
                let _ = sub.unify_argument(param, &annotated, self.resolver());
            }
        }
        sub.forget_close_matches_after(close_matches_before);
        self.diagnostics.truncate(diagnostics_before);

        Ok(())
    }

    /// Start inferring an object or tuple literal argument's slots one at a
    /// time, when one of them is a function literal with an unannotated
    /// parameter: as in tsc, a type parameter another slot binds then types
    /// that function's parameters. `test({ produce: (n: number) => n,
    /// consume: (x) => ... })` types `x` from `produce`. Returns the inference
    /// this one interrupts.
    fn start_literal_argument_inference(
        &mut self,
        arg: ExprId,
        param_ty: &Type,
        sub: &TypeParamSubstitution,
    ) -> Result<Option<LiteralArgumentInference>, CompilerFailure> {
        let enclosing = self.literal_argument_inference.take();
        let slots = match self
            .ast
            .try_expr(arg)
            .map_err(super::arena_failure)?
            .kind
            .clone()
        {
            ExprKind::ObjectLiteral { members } => {
                self.object_argument_fields(&members, param_ty)?
            }
            ExprKind::ArrayLiteral { elements } => {
                self.tuple_argument_slots(&elements, param_ty)?
            }
            _ => None,
        };
        if let Some(slots) = slots {
            self.literal_argument_inference = Some(LiteralArgumentInference {
                literal: arg,
                slots,
                sub: sub.clone(),
                fallback_echoes: Vec::new(),
            });
        }
        Ok(enclosing)
    }

    /// The fields of `param_ty` an object literal argument with `members` is
    /// inferred against one at a time, when one of them is a function literal
    /// with an unannotated parameter, or a `new` that takes its type
    /// arguments from its field's type: tsc types each against what the
    /// fields before it bound, so `{ k: "a", m: new Map() }` for `{ k: K; m:
    /// Map<K, number> }` creates a `Map<string, number>`.
    fn object_argument_fields(
        &self,
        members: &[crate::ObjectLiteralMember],
        param_ty: &Type,
    ) -> Result<Option<BTreeMap<String, crate::ObjectField>>, CompilerFailure> {
        let fields = match param_ty.peel() {
            Type::Object { fields, .. } => fields.clone(),
            interface @ Type::InterfaceRef { .. } => {
                match super::assignable::expand_interface_data_shape(interface, self.resolver()) {
                    Some(Type::Object { fields, .. }) => fields,
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        for member in members {
            let crate::ObjectLiteralMember::Field(field) = member else {
                continue;
            };
            if self.is_context_sensitive_function(field.value)? {
                return Ok(Some(fields));
            }
            let field_builds_from_type_parameters = fields
                .get(&field.name.name)
                .is_some_and(|declared| builds_from_type_parameters(&declared.ty));
            if field_builds_from_type_parameters
                && self.may_infer_type_arguments_from_context(field.value)?
            {
                return Ok(Some(fields));
            }
        }
        Ok(None)
    }

    /// Whether `expr` is a `new` of a generic class with neither type
    /// arguments nor arguments, which takes its type arguments from the type
    /// it is expected to have. tsc gives a bare `new Map()` `any` type
    /// arguments, which fit whatever the fields before it bound. Not such an
    /// expression:
    /// - a `new` with arguments, which infer the type arguments;
    /// - a class with no type parameters, which has none to take;
    /// - a generic call, whose type arguments are inferred, an unbound
    ///   context leaving them `unknown`.
    fn may_infer_type_arguments_from_context(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        let expr = super::expr::peel_parens(self.ast, expr)?;
        let ExprKind::New {
            callee,
            type_args: None,
            args,
        } = &self.ast.try_expr(expr).map_err(super::arena_failure)?.kind
        else {
            return Ok(false);
        };
        if !args.is_empty() {
            return Ok(false);
        }
        let ExprKind::Identifier(ident) = &self
            .ast
            .try_expr(*callee)
            .map_err(super::arena_failure)?
            .kind
        else {
            return Ok(false);
        };
        match self
            .lookup_named_type(&ident.name)
            .map(|symbol| &symbol.kind)
        {
            Some(crate::TypeKind::Class { generics, .. }) => Ok(!generics.is_empty()),
            // The built-in collections, such as `Map`, are declared as
            // generic interfaces with a constructor.
            _ => Ok(true),
        }
    }

    /// The type parameters in `inferred` that keep the literals a function
    /// value returns. For each, count the fields of the object literal `arg`
    /// it types in each object shape of `param_ty`, leaving out plain values
    /// (`w: 2`), and keep it when the largest count is at most one: tsc's
    /// common supertype of two function values (`{ v: () => 1, w: () => 2 }`)
    /// widens what they return to `() => number`. An empty list when `arg`
    /// spreads another object; every one of `inferred` when `arg` is not an
    /// object literal or `param_ty` has no object shape.
    pub(super) fn type_params_of_one_field(
        &self,
        arg: ExprId,
        param_ty: &Type,
        inferred: &[String],
    ) -> Result<Vec<String>, CompilerFailure> {
        let ExprKind::ObjectLiteral { members } =
            &self.ast.try_expr(arg).map_err(super::arena_failure)?.kind
        else {
            return Ok(inferred.to_vec());
        };
        let shapes = self.object_shapes(param_ty);
        if shapes.is_empty() {
            return Ok(inferred.to_vec());
        }
        // A spread may give any field, and so a second function value for any
        // type parameter.
        if members
            .iter()
            .any(|member| matches!(member, crate::ObjectLiteralMember::Spread { .. }))
        {
            return Ok(Vec::new());
        }
        let mut given_fields = Vec::new();
        for member in members {
            let crate::ObjectLiteralMember::Field(field) = member else {
                continue;
            };
            if !self.is_plain_value(field.value)? {
                given_fields.push(field.name.name.as_str());
            }
        }
        // Each object shape of the parameter (`{ kind: "a"; get: T; fallback:
        // T } | { kind: "b"; get: T }`) may be the one the literal fits.
        let most_fields_typed_by = |name: &str| {
            shapes
                .iter()
                .map(|fields| {
                    given_fields
                        .iter()
                        .filter_map(|field| fields.get(*field))
                        .filter(|field| is_or_has_type_var(&field.ty, name))
                        .count()
                })
                .max()
                .unwrap_or(0)
        };
        Ok(inferred
            .iter()
            .filter(|name| most_fields_typed_by(name) <= 1)
            .cloned()
            .collect())
    }

    /// Whether `expr` can never be a function, whatever its operands: a
    /// literal, an operator that yields a primitive, or a choice between such
    /// values, seen through parentheses and a non-null assertion. Values of
    /// other forms (a name, a call, a cast) may be one.
    fn is_plain_value(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        let kind = &self.ast.try_expr(expr).map_err(super::arena_failure)?.kind;
        Ok(match kind {
            // The forms that yield an operand (parentheses, `x!`, `&&`, `||`,
            // `??`) come before the operator arms that yield a primitive.
            ExprKind::Paren(inner)
            | ExprKind::PostfixUnary {
                op: crate::PostfixOp::NonNullAssert,
                operand: inner,
            } => self.is_plain_value(*inner)?,
            ExprKind::Binary {
                op: crate::BinOp::And | crate::BinOp::Or | crate::BinOp::NullishCoalesce,
                lhs,
                rhs,
            } => self.is_plain_value(*lhs)? && self.is_plain_value(*rhs)?,
            ExprKind::Ternary { then_, else_, .. } => {
                self.is_plain_value(*then_)? && self.is_plain_value(*else_)?
            }
            ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::ObjectLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::TemplateLiteral { .. }
            | ExprKind::Regex { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Unary { .. }
            | ExprKind::PostfixUnary { .. }
            | ExprKind::Typeof { .. }
            | ExprKind::Delete { .. }
            | ExprKind::InstanceOf { .. } => true,
            _ => false,
        })
    }

    /// The object shapes of `ty`: an object type, an interface with the
    /// members it extends, or those among a union's members.
    pub(super) fn object_shapes(&self, ty: &Type) -> Vec<BTreeMap<String, crate::ObjectField>> {
        match ty.peel() {
            Type::Object { fields, .. } => vec![fields.clone()],
            interface @ Type::InterfaceRef { .. } => {
                match super::assignable::expand_interface_data_shape(interface, self.resolver()) {
                    Some(Type::Object { fields, .. }) => vec![fields],
                    _ => Vec::new(),
                }
            }
            Type::Union(members) => members
                .iter()
                .filter(|member| !matches!(member.peel(), Type::Union(_)))
                .flat_map(|member| self.object_shapes(member))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The slots of the tuple `param_ty`, keyed by index, that an array
    /// literal argument with `elements` is inferred against one at a time,
    /// when one of them is a function literal with an unannotated parameter:
    /// `callIt([() => 0, (n) => n.toFixed()])` types `n` from the first.
    fn tuple_argument_slots(
        &self,
        elements: &[crate::ArrayLiteralElement],
        param_ty: &Type,
    ) -> Result<Option<BTreeMap<String, crate::ObjectField>>, CompilerFailure> {
        let Type::Tuple(slots) = super::expr::array_literal_hint_shape(param_ty) else {
            return Ok(None);
        };
        if slots.is_variadic() || slots.len() != elements.len() {
            return Ok(None);
        }
        let mut has_context_sensitive_element = false;
        for element in elements {
            let crate::ArrayLiteralElement::Value(value) = element else {
                return Ok(None);
            };
            has_context_sensitive_element |= self.is_context_sensitive_function(*value)?;
        }
        Ok(has_context_sensitive_element.then(|| {
            slots
                .iter()
                .enumerate()
                .map(|(index, slot)| {
                    (
                        index.to_string(),
                        crate::ObjectField::required(slot.clone()),
                    )
                })
                .collect()
        }))
    }

    /// Keep what the fields of the argument bound, and resume `enclosing`.
    fn finish_literal_argument_inference(
        &mut self,
        enclosing: Option<LiteralArgumentInference>,
        sub: &mut TypeParamSubstitution,
    ) {
        if let Some(mut finished) =
            std::mem::replace(&mut self.literal_argument_inference, enclosing)
        {
            finished
                .sub
                .bind_whole_union_fallbacks_named(&finished.fallback_echoes);
            *sub = finished.sub;
        }
    }

    /// Whether `literal`, a generic call's argument, has its fields or
    /// elements inferred one at a time.
    pub(super) fn infers_one_at_a_time(&self, literal: ExprId) -> bool {
        self.literal_argument_inference
            .as_ref()
            .is_some_and(|inference| inference.literal == literal)
    }

    /// The hint for slot `name` (a field, or a tuple element's index) of
    /// `literal`, with what its other slots bound so far, if the literal's
    /// slots are being inferred one at a time. A callback slot's parameters
    /// take the whole-union fallbacks of the type parameters still unbound, as
    /// [`fix_callback_parameters`] gives them; they apply to the hint only, so
    /// its returns or a later slot can still bind them.
    pub(super) fn argument_slot_hint(&self, literal: ExprId, name: &str) -> Option<Type> {
        let inference = self
            .literal_argument_inference
            .as_ref()
            .filter(|inference| inference.literal == literal)?;
        let slot = inference.slots.get(name)?;
        let mut sub = inference.sub.clone();
        if let Some(Type::Function { params, .. }) = function_part(&slot.ty) {
            sub.bind_whole_union_fallbacks_in(params);
        }
        Some(sub.apply_or_record(&slot.ty, &self.type_limits))
    }

    /// Infer `value`, the value of slot `name` of `literal`, with `infer`.
    /// A slot typed as a bare type parameter bound to a candidate may still
    /// widen it (`{ v: new Dog(), w: new Animal() }`), so a value the
    /// candidate fits is not reported against it, as tsc's contextual type
    /// guides without checking.
    pub(super) fn infer_argument_slot_value<R>(
        &mut self,
        literal: ExprId,
        name: &str,
        value: ExprId,
        infer: impl FnOnce(&mut Self) -> Result<R, CompilerFailure>,
    ) -> Result<R, CompilerFailure> {
        if !self.slot_widens_candidate(literal, name) {
            return infer(self);
        }
        // Already marked by an enclosing inference, which unmarks it.
        if !self.values_widening_candidates.insert(value) {
            return infer(self);
        }
        let inferred = infer(self);
        self.values_widening_candidates.remove(&value);
        inferred
    }

    /// Whether slot `name` of `literal` is typed as a bare type parameter an
    /// earlier value bound to a candidate it may still widen.
    fn slot_widens_candidate(&self, literal: ExprId, name: &str) -> bool {
        let Some(inference) = self
            .literal_argument_inference
            .as_ref()
            .filter(|inference| inference.literal == literal)
        else {
            return false;
        };
        let Some(Type::TypeVar(var)) = inference.slots.get(name).map(|slot| slot.ty.peel()) else {
            return false;
        };
        inference.sub.is_widenable(var)
    }

    /// Whether a function literal in a field of `literal` typed `field_ty`
    /// keeps the literal types it returns: `literal` is an argument of a
    /// generic call and the field is typed as a type parameter the call
    /// infers that types no other field the literal gives, as tsc keeps a
    /// literal returned where a type parameter is expected (`foo({ a: () =>
    /// 42, b(a) {} })` binds `() => 42`) but widens two such values (`{ v:
    /// () => 1, w: () => 2 }` binds `() => number`).
    pub(super) fn field_keeps_returned_literals(
        &self,
        literal: ExprId,
        field_ty: Option<&Type>,
    ) -> bool {
        let Some((argument, inferred)) = &self.fields_keeping_returned_literals else {
            return false;
        };
        *argument == literal
            && matches!(field_ty.map(Type::peel), Some(Type::TypeVar(name)) if inferred.contains(name))
    }

    /// Bind the type parameters slot `name` of `literal` determines, for the
    /// slots typed after it. A mismatch is reported when the whole argument is.
    pub(super) fn infer_from_argument_slot(
        &mut self,
        literal: ExprId,
        name: &str,
        value_ty: &Type,
    ) {
        let Some(mut inference) = self
            .literal_argument_inference
            .take_if(|inference| inference.literal == literal)
        else {
            return;
        };
        if let Some(slot) = inference.slots.get(name) {
            let before = inference.sub.clone();
            let close_matches_before = inference.sub.close_match_count();
            let _ = inference
                .sub
                .unify_argument(&slot.ty, value_ty, self.resolver());
            inference
                .sub
                .nest_close_matches_after(close_matches_before, name);
            // Only a callback field's parameters took the fallback from the
            // hint; another field binding the same type binds it for real.
            if function_part(&slot.ty).is_some() {
                let echoes = inference.sub.unbind_fallback_echoes(&before);
                inference.fallback_echoes.extend(echoes);
            }
        }
        self.literal_argument_inference = Some(inference);
    }

    /// The hint for field `name` of the object literal `literal`: an
    /// override slot's own signature, then what the literal's earlier fields
    /// bound when it is a generic call's argument, then the expected type.
    pub(super) fn object_field_hint(
        &self,
        literal: ExprId,
        name: &str,
        expected_fields: Option<&BTreeMap<String, crate::ObjectField>>,
        expected_indexes: &[crate::IndexSignature],
    ) -> Option<Type> {
        super::reserved::override_field_signature(name)
            .or_else(|| self.argument_slot_hint(literal, name))
            .or_else(|| {
                expected_field_hint(name, expected_fields, expected_indexes, self.resolver())
            })
    }

    /// Infer the fields of a generic call's object literal argument other than
    /// its function literals with an unannotated parameter, in source order,
    /// ahead of those: tsc infers such a context-sensitive field last, so a
    /// later field still binds the type parameter its parameters read
    /// (`{ cb: (t) => t.length, value: "abc" }` types `t` as `string`). The
    /// values land in `inferred` for the field loop to reuse; returns the ones
    /// already unified. Only a literal without spreads or methods is
    /// reordered, since a spread's fields and a method's `this` depend on the
    /// members before them.
    pub(super) fn infer_fields_ahead_of_callbacks(
        &mut self,
        literal: ExprId,
        members: &[crate::ObjectLiteralMember],
        expected_fields: Option<&BTreeMap<String, crate::ObjectField>>,
        expected_indexes: &[crate::IndexSignature],
        inferred: &mut super::expr::InferredObjectFields,
    ) -> Result<std::collections::BTreeSet<ExprId>, CompilerFailure> {
        let mut ahead = std::collections::BTreeSet::new();
        if !self.infers_one_at_a_time(literal) {
            return Ok(ahead);
        }
        let mut fields = Vec::new();
        for member in members {
            let crate::ObjectLiteralMember::Field(field) = member else {
                return Ok(ahead);
            };
            if matches!(
                self.ast
                    .try_expr(field.value)
                    .map_err(super::arena_failure)?
                    .kind,
                ExprKind::FunctionExpression { .. }
            ) {
                return Ok(ahead);
            }
            fields.push(field);
        }
        for field in fields {
            if self.is_context_sensitive_function(field.value)?
                || inferred.contains_key(&field.value)
                || super::reserved::is_reserved_object_field(&field.name.name)
            {
                continue;
            }
            let name = &field.name.name;
            let hint = self.object_field_hint(literal, name, expected_fields, expected_indexes);
            let expected_field_ty = expected_fields
                .and_then(|fields| fields.get(name))
                .map(|field| &field.ty);
            self.next_function_keeps_returned_literals =
                self.field_keeps_returned_literals(literal, expected_field_ty);
            let errors_before = self.error_count();
            let (typed_value, value_ty) =
                self.infer_argument_slot_value(literal, name, field.value, |this| {
                    this.infer_expr(field.value, hint.as_ref())
                })?;
            self.next_function_keeps_returned_literals = false;
            let errored = self.error_count() > errors_before;
            let unified_ty =
                if expected_field_ty.is_some_and(super::expr::is_type_parameter_position) {
                    self.widen_fresh_literals(typed_value, &value_ty)?
                } else {
                    value_ty.clone()
                };
            self.infer_from_argument_slot(literal, name, &unified_ty);
            inferred.insert(field.value, (typed_value, value_ty, errored));
            ahead.insert(field.value);
        }
        Ok(ahead)
    }

    pub(super) fn function_literal_params(
        &self,
        expr: ExprId,
    ) -> Result<Option<Vec<crate::ParamDecl>>, CompilerFailure> {
        Ok(
            match &self.ast.try_expr(expr).map_err(super::arena_failure)?.kind {
                ExprKind::Paren(inner) => self.function_literal_params(*inner)?,
                ExprKind::FunctionExpression { function, .. } => {
                    self.function_literal_params(*function)?
                }
                ExprKind::Arrow { params, .. } => Some(params.clone()),
                _ => None,
            },
        )
    }

    /// A function literal with a parameter left for its context to type,
    /// which is what TypeScript infers after the other arguments.
    pub(super) fn is_context_sensitive_function(
        &self,
        expr: ExprId,
    ) -> Result<bool, CompilerFailure> {
        Ok(self
            .function_literal_params(expr)?
            .is_some_and(|params| params.iter().any(|p| p.ty.is_none())))
    }

    /// A function literal that annotates every parameter, so it types itself.
    pub(super) fn is_fully_annotated_function(
        &self,
        expr: ExprId,
    ) -> Result<bool, CompilerFailure> {
        Ok(self
            .function_literal_params(expr)?
            .is_some_and(|params| params.iter().all(|p| p.ty.is_some())))
    }

    /// The type parameters a context-sensitive callback fixes by typing a
    /// parameter of its own, and the parameter types such callbacks are
    /// passed for.
    fn type_params_fixed_by_callbacks<'p>(
        &mut self,
        args_with_param_types: &'p [(ExprId, Type)],
        inferred_generics: &[String],
    ) -> Result<(std::collections::BTreeSet<String>, Vec<&'p Type>), CompilerFailure> {
        let mut callback_params = Vec::new();
        for (arg_id, param_ty) in args_with_param_types {
            if self.is_context_sensitive_function(*arg_id)?
                || self.literal_holds_context_sensitive_function(*arg_id)?
            {
                callback_params.push(param_ty);
            }
        }
        let names =
            self.type_params_bindable_by_later_arguments(args_with_param_types, inferred_generics)?;
        Ok((names, callback_params))
    }

    /// Infer a generic call's arguments against `params`, binding its type
    /// parameters in `sub`. A function literal with an unannotated parameter,
    /// passed for a function-typed parameter, is inferred after the others,
    /// so its hint sees what they bound: `reduce((acc, x) => acc + x, 0)` binds
    /// `U` from `0` before typing `acc`. Only such a literal is deferred:
    /// creating it runs nothing and its body sees no outer narrowing, so
    /// checking it late can't observe a later argument's assignment, while any
    /// other argument could. A fully annotated one binds from its annotations
    /// in order, as in TypeScript.
    ///
    /// `inferred_generics` names the type parameters the call infers rather
    /// than takes as written type arguments. An object literal one of them
    /// types, when only literals are its candidates, is a source for it and
    /// isn't checked for unknown fields ([`super::inference_sources`]).
    ///
    /// `signature_help` renders the callee for a mismatch diagnostic.
    #[allow(clippy::too_many_arguments)]
    fn infer_generic_arguments(
        &mut self,
        args: &[ExprId],
        params: &[Param],
        ret: &Type,
        inferred_generics: &[String],
        constraints: &BTreeMap<String, Type>,
        rest_elem_ty: &Type,
        sub: &mut TypeParamSubstitution,
        signature_help: impl Fn(&mut Self) -> String,
    ) -> Result<InferredCallArguments, CompilerFailure> {
        let has_rest = params.last().is_some_and(|p| p.rest);
        let fixed_count = params.iter().take_while(|p| !p.rest).count();
        let mut checks = Vec::new();
        let mut constraint_defaults = BTreeMap::new();
        let mut positions = Vec::with_capacity(args.len());
        let mut spread_sources = Vec::with_capacity(args.len());
        let mut next_position = 0;
        let has_call_spread = args
            .iter()
            .any(|arg| self.ast.call_spread_args.contains(arg));
        for &arg in args {
            positions.push(next_position);
            if self.ast.call_spread_args.contains(&arg) {
                let source = self.infer_expr(arg, None)?;
                let width = match source.1.peel() {
                    Type::Tuple(tuple)
                        if !tuple.is_variadic() && (next_position < fixed_count || !has_rest) =>
                    {
                        tuple.elements.len()
                    }
                    _ => 1,
                };
                next_position = next_position.saturating_add(width);
                spread_sources.push(Some(source));
            } else {
                if has_call_spread
                    && !self.is_context_sensitive_function(arg)?
                    && !self.literal_holds_context_sensitive_function(arg)?
                {
                    let hint = if next_position < fixed_count {
                        params
                            .get(next_position)
                            .map(super::expr::callable_parameter_type)
                    } else if has_rest {
                        Some(rest_elem_ty.clone())
                    } else {
                        None
                    };
                    let (typed, _) = self.with_constraint_literals(
                        arg,
                        hint.as_ref().unwrap_or(&Type::Unknown),
                        constraints,
                        sub,
                        |this, _| this.infer_expr(arg, hint.as_ref()),
                    )?;
                    self.held_arguments.insert(arg, typed);
                }
                next_position = next_position.saturating_add(1);
                spread_sources.push(None);
            }
        }
        let args_with_param_types: Vec<(ExprId, Type)> =
            args.iter()
                .enumerate()
                .map(|(i, &arg_id)| {
                    let position = positions[i];
                    let param_ty = match params.get(position) {
                        // An omittable parameter takes an explicit `undefined` too.
                        Some(param) if position < fixed_count => {
                            super::expr::callable_parameter_type(param)
                        }
                        _ if has_rest => rest_elem_ty.clone(),
                        _ => Type::Error,
                    };
                    let param_ty = if spread_sources[i].as_ref().is_some_and(
                        |(_, ty)| matches!(ty.peel(), Type::Tuple(t) if !t.is_variadic()),
                    ) && position < fixed_count
                    {
                        Type::Error
                    } else if self.ast.call_spread_args.contains(&arg_id)
                        && position >= fixed_count
                        && has_rest
                    {
                        Type::Array(Box::new(param_ty))
                    } else {
                        param_ty
                    };
                    (arg_id, param_ty)
                })
                .collect();
        let (fixed_by_callbacks, callback_params) =
            self.type_params_fixed_by_callbacks(&args_with_param_types, inferred_generics)?;
        let arguments = GenericArguments {
            inferred_generics,
            constraints,
            sourced_by_literals: self
                .literal_inferred_type_params(&args_with_param_types, inferred_generics)?,
            literal_types: LiteralTypeArguments::new(
                &args_with_param_types,
                ret,
                inferred_generics,
                constraints,
                FixedByCallbacks {
                    names: &fixed_by_callbacks,
                    callback_params: &callback_params,
                },
            ),
        };
        let mut typed_slots: Vec<Option<Vec<ExprId>>> = vec![None; args.len()];
        for deferred_pass in [false, true] {
            for (i, (arg_id, param_ty)) in args_with_param_types.iter().enumerate() {
                let (arg_id, param_ty) = (*arg_id, param_ty.clone());
                if typed_slots[i].is_some() {
                    continue;
                }
                let position = positions[i];
                if (position < fixed_count || !has_rest)
                    && let Some((source, source_ty)) = &spread_sources[i]
                    && let Type::Tuple(tuple) = source_ty.peel()
                    && !tuple.is_variadic()
                {
                    let projected = self.project_tuple_call_spread(
                        *source,
                        tuple,
                        self.ast
                            .try_expr(arg_id)
                            .map_err(super::arena_failure)?
                            .span,
                    )?;
                    for (offset, &read) in projected.iter().enumerate() {
                        let slot = position + offset;
                        let expected = if slot < fixed_count {
                            params.get(slot).map(super::expr::callable_parameter_type)
                        } else if has_rest {
                            Some(rest_elem_ty.clone())
                        } else {
                            None
                        };
                        if let Some(expected) = expected {
                            let actual = tuple.elements[offset].clone();
                            if let Err(error) =
                                sub.unify_argument(&expected, &actual, self.resolver())
                            {
                                self.unify_argument_error(
                                    error,
                                    sub,
                                    (&expected, &actual),
                                    read,
                                    false,
                                    &signature_help,
                                )?;
                            } else {
                                checks.push(ArgumentCheck {
                                    arg: read,
                                    param_ty: expected,
                                    arg_ty: actual,
                                });
                            }
                        }
                    }
                    typed_slots[i] = Some(projected);
                    continue;
                }
                let deferred = function_part(&param_ty).is_some()
                    && self.is_context_sensitive_function(arg_id)?;
                if deferred && !deferred_pass {
                    self.bind_from_annotated_params(arg_id, &param_ty, sub)?;
                }
                if deferred != deferred_pass {
                    continue;
                }
                if deferred {
                    if !constraints.is_empty() {
                        let parameters = crate::GenericParameters {
                            names: inferred_generics.to_vec(),
                            constraints: Box::new(constraints.clone()),
                            defaults: Box::default(),
                        };
                        let mut defaults = sub.clone();
                        self.bind_constraint_defaults(
                            &mut defaults,
                            &parameters,
                            self.ast
                                .try_expr(arg_id)
                                .map_err(super::arena_failure)?
                                .span,
                        )?;
                        for name in inferred_generics {
                            if takes_in_callback(&param_ty, name)
                                && sub.get(name).is_none()
                                && let Some(bound) = defaults.get(name)
                            {
                                sub.insert(name.clone(), bound.clone());
                                constraint_defaults.insert(name.clone(), bound.clone());
                            }
                        }
                    }
                    fix_callback_parameters(sub, &param_ty, inferred_generics);
                } else {
                    self.prebind_from_literal_argument(i, &args_with_param_types, &arguments, sub)?;
                }
                let errors_before = self.error_count();
                let diagnostics_before = self.diagnostics.len();
                let close_matches_before = sub.close_match_count();
                let (typed_id, arg_ty) = if let Some((typed, source_ty)) = &spread_sources[i] {
                    let typed = *typed;
                    let source_ty = source_ty.clone();
                    if position < fixed_count || !has_rest {
                        let span = self
                            .ast
                            .try_expr(arg_id)
                            .map_err(super::arena_failure)?
                            .span;
                        self.error(span, ts::spread_argument_needs_tuple_or_rest());
                        (typed, source_ty)
                    } else {
                        let element = super::expr::spread_element_type(source_ty.peel())
                            .or_else(|| self.spread_iterable_element(&source_ty));
                        let element = if let Some(element) = element {
                            element
                        } else {
                            let span = self
                                .ast
                                .try_expr(arg_id)
                                .map_err(super::arena_failure)?
                                .span;
                            self.error_with_help(
                                span,
                                ts::not_iterable(&source_ty),
                                vec![format!(
                                    "expected an array to spread or an iterable, got `{source_ty}`"
                                )],
                            );
                            Type::Error
                        };
                        self.typed_ast.call_spread_values.insert(typed);
                        (typed, Type::Array(Box::new(element)))
                    }
                } else {
                    self.infer_generic_argument(arg_id, &param_ty, &arguments, sub)?
                };
                typed_slots[i] = Some(vec![typed_id]);
                let missing_slot = position >= fixed_count && !has_rest;
                if missing_slot || matches!(arg_ty, Type::Error) {
                    continue;
                }
                // An error inferring the argument already covers a mismatch here.
                let already_reported = self.error_count() > errors_before;
                // The argument was already reported against the expected
                // result's binding; replacing it would report the result too.
                if already_reported {
                    sub.keep_replaceable_bindings(&param_ty);
                }
                let unified = if self.builds_literal(arg_id)? {
                    sub.unify_literal_argument(&param_ty, &arg_ty, self.resolver())
                } else {
                    sub.unify_argument(&param_ty, &arg_ty, self.resolver())
                };
                if unified.is_err() {
                    sub.forget_close_matches_after(close_matches_before);
                } else {
                    self.locate_argument_close_matches(
                        sub,
                        arg_id,
                        typed_id,
                        close_matches_before,
                        diagnostics_before,
                    )?;
                }
                match unified {
                    Err(error) => self.unify_argument_error(
                        error,
                        sub,
                        (&param_ty, &arg_ty),
                        typed_id,
                        already_reported,
                        &signature_help,
                    )?,
                    Ok(()) if !already_reported => checks.push(ArgumentCheck {
                        arg: typed_id,
                        param_ty,
                        arg_ty,
                    }),
                    Ok(()) => {}
                }
            }
        }
        for &arg in args {
            self.held_arguments.remove(&arg);
        }
        let dynamic_tuple = args.iter().enumerate().any(|(i, arg)| {
            self.ast.call_spread_args.contains(arg)
                && (positions[i] < fixed_count || !has_rest)
                && spread_sources[i]
                    .as_ref()
                    .is_some_and(|(_, ty)| matches!(ty.peel(), Type::Tuple(t) if !t.is_variadic()))
        });
        let raw_elements = if dynamic_tuple || has_rest || has_call_spread {
            Some(
                args.iter()
                    .enumerate()
                    .map(|(i, arg)| {
                        let source = spread_sources[i]
                            .as_ref()
                            .map(|(id, _)| *id)
                            .or_else(|| {
                                typed_slots[i].as_ref().and_then(|ids| ids.first().copied())
                            })
                            .ok_or_else(|| {
                                super::inference_failure("generic call argument not inferred")
                            })?;
                        Ok(if self.ast.call_spread_args.contains(arg) {
                            crate::TypedArrayElement::Spread(source)
                        } else {
                            crate::TypedArrayElement::Value(source)
                        })
                    })
                    .collect::<Result<Vec<_>, CompilerFailure>>()?,
            )
        } else {
            None
        };
        let sources = dynamic_tuple.then(|| raw_elements.clone()).flatten();
        Ok(InferredCallArguments {
            typed: typed_slots.into_iter().flatten().flatten().collect(),
            checks,
            spread_sources: sources,
            authored: raw_elements,
            constraint_defaults,
        })
    }

    /// Bind `T` to `never` for an empty array literal passed as a `T[]` no other
    /// argument bound, as tsc infers from the literal's `never[]`:
    /// `Array.from([])` is `never[]`, also under an enclosing call's open `a[]`.
    fn bind_from_empty_array_arguments(
        &self,
        sub: &mut TypeParamSubstitution,
        checks: &[ArgumentCheck],
    ) -> Result<(), CompilerFailure> {
        for check in checks {
            let Some(name) = array_element_type_var(&check.param_ty) else {
                continue;
            };
            if sub.is_unbound(name) && self.is_empty_array_literal(check.arg)? {
                sub.insert(name.to_string(), Type::Never);
            }
        }
        Ok(())
    }

    fn is_empty_array_literal(&self, arg: ExprId) -> Result<bool, CompilerFailure> {
        Ok(matches!(
            &self
                .typed_ast
                .try_expr(arg)
                .map_err(crate::typechecker::arena_failure)?
                .kind,
            crate::TypedExprKind::ArrayLiteral { elements, .. } if elements.is_empty()
        ))
    }

    /// Check each argument against its parameter once the call's type
    /// parameters are all bound, as tsc does after inference: unification
    /// takes an argument as a candidate, which a later one may widen past
    /// what an earlier one accepts. One `already_reported` at is skipped. An
    /// argument that fits takes the literal types it keeps against the
    /// instantiated parameter, as tsc types it in that second check.
    fn check_arguments_after_inference(
        &mut self,
        sub: &TypeParamSubstitution,
        checks: Vec<ArgumentCheck>,
        already_reported: &[Span],
    ) -> Result<(), CompilerFailure> {
        for check in checks {
            let param = sub.apply_or_record(&check.param_ty, &self.type_limits);
            let param = super::utility_types::normalize(&param, self.resolver()).unwrap_or_else(
                |exceeded| {
                    self.type_limits.record(exceeded);
                    Type::Error
                },
            );
            if super::expr::type_contains_type_var(&param) {
                continue;
            }
            // `[]` kept its slot's open element type for inference to read;
            // once bound, it is `never[]`, as an empty array is wherever it is
            // used.
            if super::expr::type_contains_type_var(&check.arg_ty)
                && self.is_empty_array_literal(check.arg)?
            {
                self.typed_ast
                    .try_expr_mut(check.arg)
                    .map_err(crate::typechecker::arena_failure)?
                    .ty = Type::Array(Box::new(Type::Never));
                continue;
            }
            if super::assignable(&check.arg_ty, &param, self.resolver()) {
                if super::expr::type_contains_type_var(&check.param_ty) {
                    self.retype_argument_literals(check.arg, &param)?;
                }
                continue;
            }
            let span = self.argument_span(check.arg)?;
            if already_reported
                .iter()
                .any(|reported| span_contains(span, *reported))
            {
                continue;
            }
            let help = self.render_help_list(self.type_mismatch_help(&param, &check.arg_ty));
            self.error_argument_mismatch(span, &param, &check.arg_ty, help);
        }
        Ok(())
    }

    /// Infer one argument of a generic call against `param_ty`, with what
    /// `sub` has bound so far as its hint, and return the type to unify with
    /// `param_ty`: a fresh literal widened where tsc would widen it.
    pub(super) fn infer_generic_argument(
        &mut self,
        arg_id: ExprId,
        param_ty: &Type,
        arguments: &GenericArguments,
        sub: &mut TypeParamSubstitution,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        // An oversized hint fails at the argument's own checkpoint. A callback
        // whose parameters need the hint takes a `never` binding as it is.
        let loose = if self.is_context_sensitive_function(arg_id)?
            || self.literal_holds_context_sensitive_function(arg_id)?
        {
            None
        } else {
            sub.without_never_bindings()
        };
        let hint = match loose {
            Some(loose) => loose.apply_or_record(param_ty, &self.type_limits),
            None => sub.apply_or_record(param_ty, &self.type_limits),
        };
        // A hint `T[K]` with `T` and `K` bound is the property's type, so a
        // callback argument takes its parameters from it.
        let hint =
            super::utility_types::normalize(&hint, self.resolver()).unwrap_or_else(|exceeded| {
                self.type_limits.record(exceeded);
                Type::Error
            });
        let diagnostics_before = self.diagnostics.len();
        let errors_before = self.error_count();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        let first = self.infer_generic_argument_with(arg_id, param_ty, hint, arguments, sub)?;
        // An object or array literal widens only what other literals bound,
        // as in tsc: one is checked against what a non-literal inferred.
        if self.error_count() == errors_before
            || !sub.mentions_candidate_binding(param_ty)
            || (self.builds_literal(arg_id)?
                && sub.mentions_non_literal_candidate_binding(param_ty))
        {
            return Ok(first);
        }
        // The binding the hint came from is only a candidate, which this
        // argument may widen: tsc infers the common supertype of the two.
        // Inferred without it, an argument that fits is not reported. A
        // callback's parameters stay fixed, as tsc fixes them.
        let first_diagnostics = self.diagnostics.split_off(diagnostics_before);
        let first_rest_packed =
            std::mem::replace(&mut self.typed_ast.rest_packed_calls, rest_packed_before);
        let mut loose = sub.without_candidate_bindings();
        for name in arguments.inferred_generics {
            if let Some(bound) = sub.get(name).filter(|_| takes_in_callback(param_ty, name)) {
                loose.insert(name.clone(), bound.clone());
            }
        }
        let loose_hint = loose.apply_or_record(param_ty, &self.type_limits);
        let second =
            self.infer_generic_argument_with(arg_id, param_ty, loose_hint, arguments, sub)?;
        if self.error_count() == errors_before {
            return Ok(second);
        }
        self.diagnostics.truncate(diagnostics_before);
        self.diagnostics.extend(first_diagnostics);
        self.typed_ast.rest_packed_calls = first_rest_packed;
        Ok(first)
    }

    /// [`Self::infer_generic_argument`] against one hint for the argument.
    fn infer_generic_argument_with(
        &mut self,
        arg_id: ExprId,
        param_ty: &Type,
        hint: Type,
        arguments: &GenericArguments,
        sub: &mut TypeParamSubstitution,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        self.with_constraint_literals(arg_id, param_ty, arguments.constraints, sub, |this, sub| {
            this.infer_generic_argument_hinted(arg_id, param_ty, hint, arguments, sub)
        })
    }

    fn infer_generic_argument_hinted(
        &mut self,
        arg_id: ExprId,
        param_ty: &Type,
        hint: Type,
        arguments: &GenericArguments,
        sub: &mut TypeParamSubstitution,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let hint = self.callback_constraint_hint(arg_id, hint, arguments.constraints, sub)?;
        let hint = self.method_interface_literal_hint(arg_id, hint, param_ty, sub)?;
        if let Type::InterfaceRef { name, .. } = hint.peel()
            && self.builds_literal(arg_id)?
        {
            let literal = super::expr::peel_parens(self.ast, arg_id)?;
            self.literal_hint_interfaces.insert(literal, name.clone());
        }
        let hint = self.literal_argument_hint(arg_id, hint, arguments.inferred_generics)?;
        let hinted_by_replaceable_binding = sub.mentions_replaceable_binding(param_ty);
        if hinted_by_replaceable_binding {
            self.arguments_with_replaceable_hints.insert(arg_id);
        }
        let enclosing = self.start_literal_argument_inference(arg_id, param_ty, sub)?;
        let params_keeping_returned_literals =
            self.type_params_of_one_field(arg_id, param_ty, arguments.inferred_generics)?;
        let enclosing_fields = self
            .fields_keeping_returned_literals
            .replace((arg_id, params_keeping_returned_literals));
        let keeps_literal = arguments.literal_types.keeps(param_ty);
        let inferred = self.with_inferred_positions(
            arg_id,
            param_ty,
            &arguments.sourced_by_literals,
            |this| {
                this.keeps_literal_types = keeps_literal;
                this.next_function_keeps_returned_literals =
                    arguments.literal_types.keeps_returned(param_ty);
                this.infer_expr(arg_id, Some(&hint))
            },
        );
        self.finish_literal_argument_inference(enclosing, sub);
        self.fields_keeping_returned_literals = enclosing_fields;
        self.arguments_with_replaceable_hints.remove(&arg_id);
        let (typed_id, arg_ty) = inferred?;
        // A parameter whose type, as instantiated so far, names `undefined`
        // takes a missing value: `x?: T`, or `T` bound to `V | undefined`.
        self.absorb_missing_into(typed_id, &hint)?;
        if keeps_literal {
            self.record_kept_literal_argument(typed_id);
        }
        // A literal that fits what the type parameter is already bound to is
        // not widened, so it doesn't conflict with that binding:
        // `pick(mode, "off")` with `mode: Mode` binds `Mode`, as tsc does when
        // the type parameter is the result (where it isn't, tsc widens to
        // `string`, and a later push of another string is SUB-1397). Nor is
        // one the call's expected result asks for: `const f: () => "a" =
        // later(c)` binds `"a"`.
        let hint_is_known = !super::expr::mentions_type_var(&hint, &|var| {
            arguments.inferred_generics.iter().any(|name| name == var)
        });
        let fits_binding = (hinted_by_replaceable_binding || hint_is_known)
            && super::assignable(&arg_ty, &hint, self.resolver());
        if arguments.literal_types.widens(param_ty)
            && !fits_binding
            && !is_literal_member_of(&arg_ty, param_ty)
            && !self.fits_without_fallback_type_params(sub, param_ty, &arg_ty)
        {
            let widened = self.widen_fresh_literals(typed_id, &arg_ty)?;
            return Ok((typed_id, widened));
        }
        Ok((typed_id, arg_ty))
    }

    fn callback_constraint_hint(
        &self,
        argument: ExprId,
        hint: Type,
        constraints: &BTreeMap<String, Type>,
        sub: &TypeParamSubstitution,
    ) -> Result<Type, CompilerFailure> {
        if self.is_context_sensitive_function(argument)?
            && let Type::TypeVar(name) = hint.peel()
            && let Some(bound) = constraints.get(name)
        {
            let mut bound = sub.apply_or_record(bound, &self.type_limits);
            let mut visited = std::collections::BTreeSet::new();
            while let Type::TypeVar(name) = bound.peel() {
                if !self.type_limits.spend_work(1) {
                    return Ok(Type::Error);
                }
                if !visited.insert(name.clone()) {
                    break;
                }
                let Some(next) = constraints.get(name) else {
                    break;
                };
                bound = sub.apply_or_record(next, &self.type_limits);
            }
            let mut callback = self.apparent_type(&bound).peel().clone();
            if let Type::Function { ret, .. } = &mut callback {
                // The bound types callback inputs, not its inferred output.
                // Checking that output against the bound happens after inference.
                // An unresolved return hint makes both expression and block
                // bodies infer their returns, just like a generic callback slot.
                **ret = hint.clone();
                return Ok(callback);
            }
        }
        Ok(hint)
    }

    /// Whether `arg_ty` fits `param_ty` without the type parameters that
    /// have a whole-union fallback. `"x"` for `T | "x"` then goes to the
    /// other members, as tsc matches it before widening, and must not bind
    /// the type parameter widened (see `unify_with_member_beside_fallback`).
    fn fits_without_fallback_type_params(
        &self,
        sub: &TypeParamSubstitution,
        param_ty: &Type,
        arg_ty: &Type,
    ) -> bool {
        sub.without_fallback_type_params(param_ty, &self.type_limits)
            .is_some_and(|concrete| super::assignable(arg_ty, &concrete, self.resolver()))
    }

    /// The hint for an object literal argument for an interface with methods
    /// whose type arguments are still being inferred: the interface with
    /// what the literal's own members bind. The literal is typed as the
    /// interface, which binds nothing, so its members are first inferred
    /// against the interface's fields and methods as a plain shape, whose
    /// diagnostics are dropped: `get({ v: 1, get() { return 1; } })` for
    /// `Getter<T>` takes `Getter<number>` as its hint.
    fn method_interface_literal_hint(
        &mut self,
        arg_id: ExprId,
        hint: Type,
        param_ty: &Type,
        sub: &TypeParamSubstitution,
    ) -> Result<Type, CompilerFailure> {
        let Type::InterfaceRef {
            mangled,
            name,
            args,
            ..
        } = hint.peel()
        else {
            return Ok(hint);
        };
        if !super::expr::type_contains_type_var(&hint)
            || !matches!(
                self.ast
                    .try_expr(arg_id)
                    .map_err(super::arena_failure)?
                    .kind,
                ExprKind::ObjectLiteral { .. }
            )
            || !self.resolver().interface_has_methods(mangled, name)
        {
            return Ok(hint);
        }
        let Some(fields) = self.structural_form(mangled, name, args) else {
            return Ok(hint);
        };
        let shape = Type::Object {
            fields,
            index: None,
            more_indexes: Vec::new(),
        };
        let diagnostics_before = self.diagnostics.len();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        let scratch = self.infer_expr(arg_id, Some(&shape));
        self.diagnostics.truncate(diagnostics_before);
        self.typed_ast.rest_packed_calls = rest_packed_before;
        let (_, scratch_ty) = scratch?;
        // A member that conflicts with what an earlier one bound is then
        // reported against that binding, as tsc reports it.
        let mut bound = sub.clone();
        let _ = bound.unify_argument(&shape, &scratch_ty, self.resolver());
        Ok(bound.apply_or_record(param_ty, &self.type_limits))
    }

    /// The hint for an object or array literal argument, with each data-only
    /// interface whose type arguments are still being inferred replaced by
    /// its fields, so the literal keeps its own field types to bind them
    /// from. Typed as `Box<T>` itself, it would bind nothing
    /// (`unbox({ v: "s" })`). A function literal's return gets the same
    /// treatment, for the literals it returns (`fn(() => ({ v: "f" }))`).
    fn literal_argument_hint(
        &self,
        arg_id: ExprId,
        hint: Type,
        inferred_generics: &[String],
    ) -> Result<Type, CompilerFailure> {
        if self.builds_literal(arg_id)? {
            return Ok(expand_hint_interfaces(
                &hint,
                inferred_generics,
                self.resolver(),
            ));
        }
        // The expansion drops `readonly`, which a retried `flatMap` callback
        // needs, and `U | readonly U[]` names no interface to expand.
        if self.retried_flat_map_callback == Some(arg_id)
            || self.function_literal_params(arg_id)?.is_none()
        {
            return Ok(hint);
        }
        let Type::Function {
            generics,
            params,
            optional,
            ret,
            predicate,
            has_rest,
        } = hint.peel()
        else {
            return Ok(hint);
        };
        Ok(Type::Function {
            generics: generics.clone(),
            params: params.clone(),
            optional: *optional,
            ret: Box::new(expand_hint_interfaces(
                ret,
                inferred_generics,
                self.resolver(),
            )),
            predicate: predicate.clone(),
            has_rest: *has_rest,
        })
    }

    /// Whether `expr` is an object or array literal, in parentheses or as both
    /// of a conditional's branches.
    pub(super) fn builds_literal(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        Ok(
            match &self.ast.try_expr(expr).map_err(super::arena_failure)?.kind {
                ExprKind::ObjectLiteral { .. } | ExprKind::ArrayLiteral { .. } => true,
                ExprKind::Paren(inner) => self.builds_literal(*inner)?,
                ExprKind::Ternary { then_, else_, .. } => {
                    self.builds_literal(*then_)? && self.builds_literal(*else_)?
                }
                _ => false,
            },
        )
    }

    /// The source of an `Array.from` call when it is an array-like `{ length }`
    /// rather than an array, iterator or iterable. Only an object type is an
    /// array-like: TypeScript's `ArrayLike` has a number index signature,
    /// which an object type has implicitly and an interface or class doesn't.
    /// A source with a string index signature or an index-named field is
    /// rejected too, since those entries would be its elements.
    fn array_like_source(
        &mut self,
        typed_args: &[ExprId],
    ) -> Result<Option<Type>, crate::compiler_error::CompilerFailure> {
        let Some(source) = typed_args.first() else {
            return Ok(None);
        };
        let source = self
            .typed_ast
            .try_expr(*source)
            .map_err(crate::typechecker::arena_failure)?;
        let (source_ty, source_span) = (source.ty.clone(), source.span);
        if matches!(source_ty.peel(), Type::Error | Type::Unknown) {
            return Ok(None);
        }
        let iterable = Type::union(vec![
            Type::Readonly(Box::new(Type::Array(Box::new(Type::Unknown)))),
            Type::prelude_interface("Iterator".to_string(), vec![Type::Unknown]),
            Type::prelude_interface("Iterable".to_string(), vec![Type::Unknown]),
        ]);
        let has_length = crate::runtime::prelude::array::array_like_type();
        // A source that is neither was already reported against the parameter.
        if super::assignable(&source_ty, &iterable, self.resolver())
            || !super::assignable(&source_ty, &has_length, self.resolver())
        {
            return Ok(None);
        }
        if self.has_keyed_entries(&source_ty) {
            self.error_with_help(
                source_span,
                format!(
                    "`Array.from` doesn't read the keyed entries of `{source_ty}`: Submilli \
                     treats an array-like `{{ length }}` as having no elements"
                ),
                vec!["convert the entries to an array first, or pass an array".to_string()],
            );
            return Ok(None);
        }
        if !matches!(source_ty.peel(), Type::Object { .. }) {
            self.error_with_help(
                source_span,
                format!(
                    "`Array.from` takes an array-like only as an object type: `{source_ty}` \
                     has no number index signature, so it isn't an `ArrayLike`"
                ),
                vec![
                    "annotate the value with an object type such as `{ length: number }`, or \
                     pass an array"
                        .to_string(),
                ],
            );
            return Ok(None);
        }
        Ok(Some(source_ty))
    }

    /// Whether an array-like source may hold entries JavaScript reads as its
    /// elements: a string index signature, or a field named by an array index.
    fn has_keyed_entries(&self, source: &Type) -> bool {
        if self.resolver().has_index_signature(source) {
            return true;
        }
        match source.peel() {
            Type::Object { fields, .. } => fields.keys().any(|name| is_array_index(name)),
            Type::Union(members) => members.iter().any(|member| self.has_keyed_entries(member)),
            _ => false,
        }
    }

    /// `Array.from` of an array-like with no callback makes an array of
    /// `undefined`, which only an element type admitting it can hold.
    fn reject_array_like_element_type(&mut self, element: &Type, span: Span) {
        if admits_undefined(element) {
            return;
        }
        self.error_with_help(
            span,
            format!(
                "`Array.from` of an array-like `{{ length }}` has no elements, so it makes an \
                 array of `undefined`, not of `{element}`"
            ),
            vec![
                "give the array an element type that admits `undefined`, such as \
                 `(number | undefined)[]`, or pass a callback that builds each element from its \
                 index"
                    .to_string(),
            ],
        );
    }

    /// `Array.from({ length }, mapFn)` calls `mapFn` with `undefined` for each
    /// element. A callback whose element type doesn't admit `undefined` would
    /// read it as its declared type (`v: number` gives `undefined + i`, not a
    /// number), so it is refused rather than run with a wrong value.
    fn reject_array_like_element_annotation(
        &mut self,
        typed_args: &[ExprId],
        mapper_type: Option<&Type>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let Some(mapper) = typed_args.get(1) else {
            return Ok(());
        };
        let Some(Type::Function { params, .. }) = mapper_type.map(Type::peel) else {
            return Ok(());
        };
        let Some(element) = params.first() else {
            return Ok(());
        };
        if admits_undefined(element) {
            return Ok(());
        }
        let span = self
            .typed_ast
            .try_expr(*mapper)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        self.error_with_help(
            span,
            format!(
                "`Array.from` of an array-like `{{ length }}` has no elements, so the callback's \
                 element parameter receives `undefined`, not a `{element}`"
            ),
            vec![
                "declare the element parameter as `unknown` or a type that admits `undefined`, or \
                 leave it unannotated, and build the value from the index"
                    .to_string(),
            ],
        );
        Ok(())
    }

    /// Handle an argument that didn't unify with its parameter: a structural
    /// match may still bind it; otherwise report it, unless `already_reported`.
    fn unify_argument_error(
        &mut self,
        error: UnifyError,
        sub: &mut TypeParamSubstitution,
        (param_ty, arg_ty): (&Type, &Type),
        arg: ExprId,
        already_reported: bool,
        signature_help: &impl Fn(&mut Self) -> String,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let arg_span = self.argument_span(arg)?;
        let _: () = match error {
            UnifyError::Conflict { .. } if already_reported => {}
            UnifyError::Conflict { name, prev, new } => self.error_with_help(
                arg_span,
                ts::argument_not_assignable(&new, &prev),
                vec![format!(
                    "type parameter `{name}` already bound to `{prev}`, cannot bind to `{new}`"
                )],
            ),
            UnifyError::Mismatch { expected, got } => {
                if self.structural_member_unify(sub, param_ty, arg_ty) || already_reported {
                    return Ok(());
                }
                let expected = sub.apply_or_record(&expected, &self.type_limits);
                let mut help = vec![signature_help(self)];
                help.extend(self.render_help_list(self.type_mismatch_help(&expected, &got)));
                // The error can be about a part of the argument, such as an
                // array's element type.
                if got == *arg_ty {
                    self.error_argument_mismatch(arg_span, &expected, &got, help);
                } else {
                    self.error_type_mismatch(arg_span, &expected, &got, help);
                }
            }
        };
        Ok(())
    }

    /// Locate the close matches the argument `arg` (typed as `typed_arg`)
    /// recorded after the first `close_matches_before`, each at the field it
    /// came from, and drop those an error reported since
    /// `diagnostics_before` lies inside: an error inside a close match's field
    /// usually is that mismatch, while one elsewhere in the argument (a
    /// callback field's body) leaves it to report.
    fn locate_argument_close_matches(
        &self,
        sub: &mut TypeParamSubstitution,
        arg: ExprId,
        typed_arg: ExprId,
        close_matches_before: usize,
        diagnostics_before: usize,
    ) -> Result<(), CompilerFailure> {
        let arg_span = self.argument_span(typed_arg)?;
        sub.locate_close_matches_after(close_matches_before, |path| {
            self.argument_field_span(arg, path).unwrap_or(arg_span)
        });
        let reported: Vec<Span> = self
            .diagnostics
            .get(diagnostics_before..)
            .unwrap_or_default()
            .iter()
            .filter(|diagnostic| diagnostic.severity == crate::Severity::Error)
            .map(|diagnostic| diagnostic.span)
            .collect();
        sub.retain_close_matches_after(close_matches_before, |close_match| {
            close_match
                .argument_span
                .is_some_and(|span| !reported.iter().any(|error| span_contains(span, *error)))
        });
        Ok(())
    }

    /// The span of the value of field `path` of the object literal argument
    /// `arg`, as deep as the literal spells the path out; `None` when it names
    /// no field of a literal.
    fn argument_field_span(&self, arg: ExprId, path: &[String]) -> Option<Span> {
        let mut expr = self.ast.try_expr(arg).ok()?;
        let mut found = None;
        for name in path {
            while let ExprKind::Paren(inner) = expr.kind {
                expr = self.ast.try_expr(inner).ok()?;
            }
            let ExprKind::ObjectLiteral { members } = &expr.kind else {
                break;
            };
            let value = members.iter().rev().find_map(|member| match member {
                crate::ObjectLiteralMember::Field(field) if field.name.name == *name => {
                    Some(field.value)
                }
                _ => None,
            });
            let Some(value) = value else {
                break;
            };
            expr = self.ast.try_expr(value).ok()?;
            found = Some(expr.span);
        }
        found
    }

    fn argument_span(&self, arg: ExprId) -> Result<Span, crate::compiler_error::CompilerFailure> {
        Ok(self
            .typed_ast
            .try_expr(arg)
            .map_err(crate::typechecker::arena_failure)?
            .span)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_generic_call(
        &mut self,
        callee_ident: Ident,
        generics: crate::GenericParameters,
        params: Vec<Param>,
        ret: Type,
        mangled: crate::MangledName,
        predicate: Option<crate::TypePredicate>,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
        callee: GenericCallee,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mut sub = TypeParamSubstitution::new();
        let type_args_written = type_args.is_some();
        let errors_at_call = self.error_count();
        // A checked host call (`session.get<T>`, `llm.call<T>`, …) is a
        // generic host function: the host reads `T` from its
        // `$TypeDescriptor` in the call's `$types` environment — its
        // predicate, and for a schema call the JSON Schema codegen emits —
        // and checks its result against it, so the call lowers as any generic
        // call does. The typechecker only gates what `T` may be, and the
        // call's row says what an unwritten `T` means: consulted below where
        // `T` is defaulted or reported unbound, and where the gate runs.
        let checked = crate::stdlib::checked_call::checked_call(&mangled);

        if let Some(targs) = &type_args {
            let required = required_type_argument_count(&generics);
            if targs.len() < required || targs.len() > generics.len() {
                let help =
                    self.generic_callee_lift(callee, &callee_ident, &generics, &params, &ret);
                let expected = if required == generics.len() {
                    format!("{}", generics.len())
                } else {
                    format!("{required}-{}", generics.len())
                };
                self.error_with_help(
                    span,
                    ts::type_argument_count(&expected, targs.len()),
                    vec![help],
                );
            }
            let subject = callee.subject(&callee_ident.name, &generics);
            for (name, annot) in generics.iter().zip(targs.iter()) {
                let resolved = self.resolve_call_type_argument(annot, &subject)?;
                sub.insert(name.clone(), resolved);
            }
            if targs.len() >= required && targs.len() < generics.len() {
                self.fill_default_type_arguments(&generics, targs.len(), &mut sub, span)?;
            }
        }

        // The expected type may supply a checked call's `T`
        // (`const r: Report = agents.run(a, i)`), and the call is then
        // checked against it like a written one.
        if let Some(want) = expected.filter(|want| pins_type_parameters(want)) {
            self.bind_from_expected_result(&mut sub, &ret, want);
        }

        let has_rest = params.last().is_some_and(|p| p.rest);
        let fixed_count = params.iter().take_while(|p| !p.rest).count();
        let max_args = if has_rest { usize::MAX } else { params.len() };
        let min_args = super::expr::required_parameter_count(&params);
        let arity_ok = args.len() >= min_args && args.len() <= max_args;
        if !arity_ok
            && !args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            let help = self.generic_callee_lift(callee, &callee_ident, &generics, &params, &ret);
            let msg = super::diagnostics::argument_count_message(
                min_args,
                (!has_rest).then_some(max_args),
                args.len(),
            );
            self.error_with_help(span, msg, vec![help]);
        }

        let rest_elem_ty: Type = if has_rest {
            match &params
                .last()
                .ok_or_else(|| super::inference_failure("rest signature has no parameters"))?
                .ty
                .rest_element()
            {
                Some(elem) => Type::clone(elem),
                None => Type::Error,
            }
        } else {
            Type::Error
        };

        let signature_help = |this: &mut Self| {
            this.generic_callee_lift(callee, &callee_ident, &generics, &params, &ret)
        };
        let errors_before_args = self.error_count();
        let inferred_generics: &[String] = if type_args_written { &[] } else { &generics };
        let InferredCallArguments {
            typed: mut typed_args,
            checks: argument_checks,
            spread_sources,
            authored,
            constraint_defaults,
        } = self.infer_generic_arguments(
            &args,
            &params,
            &ret,
            inferred_generics,
            &generics.constraints,
            &rest_elem_ty,
            &mut sub,
            signature_help,
        )?;
        let expanded_arity_ok = typed_args.len() >= min_args && typed_args.len() <= max_args;
        if !expanded_arity_ok
            && args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
            && self.error_count() == errors_before_args
        {
            self.error(
                span,
                super::diagnostics::argument_count_message(
                    min_args,
                    (!has_rest).then_some(max_args),
                    typed_args.len(),
                ),
            );
        }
        self.bind_from_empty_array_arguments(&mut sub, &argument_checks)?;

        self.record_generic_authored_arguments(span, authored, &typed_args, params.len())?;
        if expanded_arity_ok && spread_sources.is_none() {
            self.fill_omitted_defaults(&params, typed_args.len(), span, &mut typed_args)?;
        }
        // Packed rest array has type T[] — a composite, not a bare TypeVar —
        // so the GenericArgument zip tags it is_generic: false.
        if expanded_arity_ok && has_rest && spread_sources.is_none() {
            self.pack_rest_tail(fixed_count, rest_elem_ty.clone(), span, &mut typed_args)?;
        }

        bind_unconstrained_union_fallbacks(&mut sub, &generics);
        let close_match_spans = self.check_deferred_close_matches(&mut sub, span);
        self.bind_leftover_type_parameters(&mut sub, &generics, &ret, expected, errors_before_args);
        if let Some(checked) = &checked
            && self
                .settle_unwritten_checked_type(checked, &mut sub, &generics, errors_at_call, span)?
                .is_err()
        {
            return Ok((TypedExprKind::Null, Type::Error));
        }
        let mut inferred_fallbacks =
            self.bind_uninferred_type_parameters(&mut sub, &generics, &mangled, span)?;
        if let Err(unbound) = sub
            .resolve_all(&generics, &self.type_limits)
            .map_err(type_limit_at(span))?
        {
            self.error_with_help(
                span,
                format!(
                    "cannot infer type parameter(s) {}; consider adding an explicit type argument",
                    unbound
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                vec![callee.explicit_arg_hint(
                    &callee_ident.name,
                    &generics,
                    &sub,
                    &self.type_limits,
                )],
            );
        }

        inferred_fallbacks.extend(unchanged_constraint_defaults(&sub, constraint_defaults));
        if !type_args_written {
            self.constrain_inferred_arguments(&generics, &mut sub, &mut inferred_fallbacks, span)?;
        }
        self.check_generic_constraints(&generics, &sub, &inferred_fallbacks, span)?;
        self.check_arguments_after_inference(&sub, argument_checks, &close_match_spans)?;
        if let Some(sources) = spread_sources {
            let fixed = params
                .iter()
                .take(fixed_count)
                .map(|p| self.instantiate(&sub, &super::expr::callable_parameter_type(p), span))
                .collect::<Result<Vec<_>, _>>()?;
            let rest = has_rest
                .then(|| self.instantiate(&sub, &rest_elem_ty, span))
                .transpose()?;
            typed_args = self.collect_call_arguments(&sources, &fixed, rest.as_ref(), span)?;
        }
        let result_ty = self.instantiate(&sub, &ret, span)?;

        // The gate of a checked host call. It declares exactly one type
        // parameter, the checked `T`, bound by now by the program, by the
        // expected type or by the call's default; its descriptor (and a
        // schema call's schema) rides in the `$types` environment and never
        // in the argument list, so a program that writes an extra argument
        // gets the ordinary arity error. A failed gate (an unschemable or
        // unverifiable `T`) makes the whole call an error and builds no node.
        // The checked type is the type argument itself: `agents.run<T>`
        // returns it, `llm.call<T>` returns an envelope holding it,
        // `session.get<T>` returns it or `undefined`.
        let checked_ty = if checked.is_some() {
            let Some(type_param) = generics.first() else {
                return Err(super::inference_failure(
                    "a checked host call declares its type parameter",
                )
                .with_span(span));
            };
            Some(self.instantiate(&sub, &Type::TypeVar(type_param.clone()), span)?)
        } else {
            None
        };
        if let Some(checked) = &checked
            && let Some(checked_ty) = &checked_ty
            && self
                .checked_call_gate(checked, checked_ty, type_args_written, span)
                .is_err()
        {
            return Ok((TypedExprKind::Null, Type::Error));
        }
        self.record_generic_call_arguments(&typed_args, &params, &ret, type_args_written);

        let generic_args: Vec<crate::GenericArgument> = typed_args
            .into_iter()
            .zip(params.iter())
            .map(|(expr, p)| crate::GenericArgument {
                expr,
                is_generic: p.ty.lowers_to_erased_slot(),
            })
            .collect();
        let return_cast = if return_erases_to_object_slot(&ret) {
            Some(result_ty.clone())
        } else {
            None
        };
        let type_predicate = match predicate {
            Some(p) => Some(Box::new(crate::TypePredicate {
                parameter_index: p.parameter_index,
                asserted_type: self.instantiate(&sub, &p.asserted_type, span)?,
                kind: p.kind,
                subject: p.subject,
            })),
            None => None,
        };
        let runtime_args: Vec<_> = generics
            .iter()
            .map(|name| self.instantiate(&sub, &Type::TypeVar(name.clone()), span))
            .collect::<Result<_, _>>()?;
        for arg in &runtime_args {
            self.record_runtime_type_test(arg)?;
        }
        if let GenericCallee::Value(callee) = callee {
            return Ok((
                TypedExprKind::CallClosure {
                    receiver: None,
                    callee,
                    args: generic_args.into_iter().map(|arg| arg.expr).collect(),
                    type_args: runtime_args,
                },
                result_ty,
            ));
        }
        let call = TypedExprKind::GenericCall {
            mangled,
            type_args: runtime_args,
            args: generic_args,
            return_cast,
            type_predicate,
        };
        Ok((call, result_ty))
    }

    /// A value of a generic function type where a non-generic function type
    /// is expected becomes an `InstantiateFunction`: its type arguments are
    /// inferred against the target ([`Self::instantiation`]) and bound once,
    /// at this conversion, as tsc instantiates a generic signature in context.
    pub(super) fn instantiate_generic_value(
        &mut self,
        (value, ty): (ExprId, Type),
        expected: Option<&Type>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let Some(expected) = expected else {
            return Ok((value, ty));
        };
        let span = self
            .typed_ast
            .try_expr(value)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        let Some((type_args, target_ty)) = self.instantiation(&ty, expected, span)? else {
            return Ok((value, ty));
        };
        for argument in &type_args {
            self.record_runtime_type_test(argument)?;
        }
        let id = self
            .typed_ast
            .try_push_expr(crate::TypedExpr {
                kind: TypedExprKind::InstantiateFunction { value, type_args },
                span,
                ty: target_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok((id, target_ty))
    }

    /// The type arguments that instantiate `ty`, a generic function type, to
    /// the non-generic function type `expected` asks for, with that target;
    /// `None` when `ty` isn't generic, the target is generic itself or still
    /// has inference variables of a call around it, or no instantiation
    /// fits. Unresolved type parameters take their bound, or `unknown`.
    pub(super) fn instantiation(
        &self,
        ty: &Type,
        expected: &Type,
        span: Span,
    ) -> Result<Option<(Vec<Type>, Type)>, CompilerFailure> {
        let Type::Function { generics: own, .. } = ty.peel() else {
            return Ok(None);
        };
        if own.is_empty() {
            return Ok(None);
        }
        let Some(target_ty) = sole_function_type(expected) else {
            return Ok(None);
        };
        let Type::Function {
            generics,
            params: target_params,
            ret: target_ret,
            ..
        } = target_ty.peel()
        else {
            return Ok(None);
        };
        if !generics.is_empty() || has_free_type_vars(&target_ty) {
            return Ok(None);
        }
        let erased = ty.peel().clone().with_type_parameters(Default::default());
        let Type::Function {
            params: own_params,
            ret: own_ret,
            ..
        } = &erased
        else {
            return Ok(None);
        };
        // tsc's candidate order: parameters as far as both go, then the
        // result, then parameters that hold a function type, whose own
        // parameters only bound a type parameter from above. When that
        // instantiation doesn't fit, those come first instead (tsc falls back
        // to such a candidate). A `void` result is one the caller drops, so it
        // says nothing about the type parameters.
        let pairs: Vec<(&Type, &Type)> = own_params.iter().zip(target_params).collect();
        let holds_callback = |ty: &Type| {
            crate::type_size::any_node(ty, &|node| matches!(node.peel(), Type::Function { .. }))
        };
        for callbacks_first in [false, true] {
            let mut inferred = TypeParamSubstitution::new();
            let unify_params = |inferred: &mut TypeParamSubstitution, callbacks: bool| {
                for (own_param, target_param) in pairs
                    .iter()
                    .filter(|(own, _)| holds_callback(own) == callbacks)
                {
                    let _ = inferred.unify(own_param, target_param, self.resolver());
                }
            };
            if callbacks_first {
                unify_params(&mut inferred, true);
            }
            unify_params(&mut inferred, false);
            if !target_ret.is_void() {
                let _ = inferred.unify(own_ret, target_ret, self.resolver());
            }
            if !callbacks_first {
                unify_params(&mut inferred, true);
            }
            if let Some(type_args) =
                self.fitting_instantiation(own, &erased, &inferred, &target_ty, span)?
            {
                return Ok(Some((type_args, target_ty)));
            }
        }
        Ok(None)
    }

    /// The type arguments `inferred` gives `own`'s type parameters (their
    /// bound, or `unknown`, where it gives none), when `erased` instantiated
    /// with them fits `target` and the inferred ones meet their bounds.
    fn fitting_instantiation(
        &self,
        own: &crate::GenericParameters,
        erased: &Type,
        inferred: &TypeParamSubstitution,
        target: &Type,
        span: Span,
    ) -> Result<Option<Vec<Type>>, CompilerFailure> {
        let mut bindings = BTreeMap::new();
        for name in &own.names {
            if inferred.get(name).is_some() {
                let argument = inferred
                    .apply(&Type::TypeVar(name.clone()), &self.type_limits)
                    .map_err(type_limit_at(span))?;
                bindings.insert(name.clone(), argument);
            }
        }
        let names_own = |ty: &Type| {
            crate::type_size::any_node(
                ty,
                &|node| matches!(node, Type::TypeVar(name) if own.names.contains(name)),
            )
        };
        // An uninferred parameter takes its bound, with the others
        // substituted in, or `unknown`; repeated while that settles a bound
        // naming a later uninferred parameter.
        let bound_of = |name: &String, bindings: &BTreeMap<String, Type>| {
            own.constraints
                .get(name)
                .map_or(Ok(Type::Unknown), |bound| {
                    substitute_typevars(bound, bindings, &self.type_limits)
                })
        };
        for _ in 0..own.names.len() {
            let mut settled = false;
            for name in &own.names {
                if bindings.contains_key(name) {
                    continue;
                }
                let argument = bound_of(name, &bindings).map_err(type_limit_at(span))?;
                if !names_own(&argument) {
                    bindings.insert(name.clone(), argument);
                    settled = true;
                }
            }
            if !settled {
                break;
            }
        }
        // What still names an own parameter (an F-bound, a cycle) takes
        // `unknown` for it.
        let unknowns: BTreeMap<String, Type> = own
            .names
            .iter()
            .map(|name| (name.clone(), Type::Unknown))
            .collect();
        for name in &own.names {
            if !bindings.contains_key(name) {
                let argument = bound_of(name, &bindings).map_err(type_limit_at(span))?;
                let argument = substitute_typevars(&argument, &unknowns, &self.type_limits)
                    .map_err(type_limit_at(span))?;
                bindings.insert(name.clone(), argument);
            }
        }
        // An inferred argument naming an own parameter has no descriptor to
        // bind.
        if bindings.values().any(names_own) {
            return Ok(None);
        }
        let instantiated = substitute_typevars(erased, &bindings, &self.type_limits)
            .map_err(type_limit_at(span))?;
        // Only inferred arguments are checked against their bounds; an
        // uninferred one took its bound, or `unknown` for a self-reference.
        let bounds_hold = own.constraints.iter().all(|(name, bound)| {
            if inferred.get(name).is_none() {
                return true;
            }
            match (
                bindings.get(name),
                substitute_typevars(bound, &bindings, &self.type_limits),
            ) {
                (Some(argument), Ok(bound)) => {
                    super::assignable::assignable(argument, &bound, self.resolver())
                }
                _ => false,
            }
        });
        if !bounds_hold || !super::assignable::assignable(&instantiated, target, self.resolver()) {
            return Ok(None);
        }
        Ok(Some(
            own.names
                .iter()
                .filter_map(|name| bindings.get(name).cloned())
                .collect(),
        ))
    }

    fn record_generic_authored_arguments(
        &mut self,
        span: Span,
        authored: Option<Vec<crate::TypedArrayElement>>,
        typed_args: &[ExprId],
        sig_param_count: usize,
    ) -> Result<(), CompilerFailure> {
        if let Some(authored) = authored {
            let elements = self.materialize_call_elements(&authored)?;
            self.typed_ast.record_authored_arguments(span, elements);
        } else if typed_args.len() < sig_param_count {
            let elements = typed_args
                .iter()
                .copied()
                .map(crate::TypedArrayElement::Value)
                .collect();
            self.typed_ast.record_authored_arguments(span, elements);
        }
        Ok(())
    }
}

/// An argument that unified with its parameter, to check against the
/// parameter once inference is done.
struct ArgumentCheck {
    arg: ExprId,
    param_ty: Type,
    arg_ty: Type,
}

fn unchanged_constraint_defaults(
    sub: &TypeParamSubstitution,
    defaults: BTreeMap<String, Type>,
) -> Vec<String> {
    defaults
        .into_iter()
        .filter_map(|(name, ty)| (sub.get(&name) == Some(&ty)).then_some(name))
        .collect()
}

/// What every argument of one generic call is inferred with.
pub(super) struct GenericArguments<'a> {
    /// The type parameters the call infers rather than takes as written.
    pub(super) inferred_generics: &'a [String],
    constraints: &'a BTreeMap<String, Type>,
    /// Those that only object and array literals are candidates for
    /// ([`super::inference_sources`]).
    sourced_by_literals: Vec<String>,
    literal_types: LiteralTypeArguments,
}

/// What a call does with the literal type of an argument passed straight for
/// one of its inferred type parameters, as tsc does: a parameter the result
/// is (`id<T>(x: T): T`, or a union naming it) keeps the literal (`id(1)` is
/// `1`), and any other widens a fresh one (`box(c)` with `const c = "a"`
/// is a `{ v: string }`), so the result can hold other values. An annotated
/// literal type is not fresh and stays.
///
/// This applies only to a type parameter every parameter names at its top
/// level: one nested in another (`append<T>(a: T[], x: T)`) has candidates
/// tsc doesn't widen. Several kept literals of one primitive bind their
/// union (`pick(1, 2)` is a `1 | 2`).
struct LiteralTypeArguments {
    kept: Vec<String>,
    /// Those of `kept` with one candidate: a function literal passed for one
    /// keeps the literals it returns, where several such candidates widen
    /// theirs (`pick(() => "a", () => "b")` binds `() => string`).
    sole: Vec<String>,
    widened: Vec<String>,
}

impl LiteralTypeArguments {
    fn new(
        args: &[(ExprId, Type)],
        ret: &Type,
        inferred_generics: &[String],
        constraints: &BTreeMap<String, Type>,
        fixed: FixedByCallbacks<'_>,
    ) -> Self {
        let in_result = top_level_type_params(ret);
        let mut kept = Vec::new();
        let mut sole = Vec::new();
        let mut widened = Vec::new();
        for name in inferred_generics {
            if constraints
                .get(name)
                .is_some_and(|bound| literal_constraint(bound, constraints))
            {
                kept.push(name.clone());
                continue;
            }
            let mentioning: Vec<&Type> = args
                .iter()
                .map(|(_, param)| param)
                .filter(|param| super::expr::mentions_type_var(param, &|var| var == name))
                .collect();
            if fixed.widens(name, &mentioning) {
                widened.push(name.clone());
                continue;
            }
            let only_top_level = mentioning
                .iter()
                .all(|param| top_level_type_params(param).contains(&name.as_str()));
            if mentioning.is_empty() || !only_top_level {
                continue;
            }
            if in_result.contains(&name.as_str()) {
                if mentioning.len() == 1 {
                    sole.push(name.clone());
                }
                kept.push(name.clone());
            } else {
                widened.push(name.clone());
            }
        }
        Self {
            kept,
            sole,
            widened,
        }
    }

    /// Whether an argument for `param` keeps its literal type.
    fn keeps(&self, param: &Type) -> bool {
        top_level_type_params(param)
            .iter()
            .any(|name| self.kept.iter().any(|kept| kept == name))
    }

    /// Whether a function literal passed for `param` keeps the literal types
    /// it returns.
    fn keeps_returned(&self, param: &Type) -> bool {
        top_level_type_params(param)
            .iter()
            .any(|name| self.sole.iter().any(|sole| sole == name))
    }

    /// Whether an argument for `param` widens its fresh literal types.
    fn widens(&self, param: &Type) -> bool {
        top_level_type_params(param)
            .iter()
            .any(|name| self.widened.iter().any(|widened| widened == name))
    }
}

fn literal_constraint(ty: &Type, constraints: &BTreeMap<String, Type>) -> bool {
    match ty.peel() {
        Type::String
        | Type::Number
        | Type::Boolean
        | Type::BigInt
        | Type::StringLiteral(_)
        | Type::NumberLiteral(_)
        | Type::BooleanLiteral(_)
        | Type::BigIntLiteral(_)
        | Type::TemplateLiteral { .. } => true,
        Type::Union(members) => members
            .iter()
            .any(|member| literal_constraint(member, constraints)),
        // `V extends T["kind"]` with `T extends { kind: "a" | "b" }` keeps
        // `"a"`, as the property's constraint is primitive.
        Type::IndexedAccess { object, index } => constraint_property(object, index, constraints)
            .is_some_and(|property| literal_constraint(&property, constraints)),
        // `K extends keyof T` (or `Extract<keyof T, string>`) keeps `"a"` a
        // literal, as in tsc.
        bound => super::constraint_literals::literal_bound(bound),
    }
}

/// The property `object[index]` names in `object`'s declared bound, when
/// `object` is a type parameter of the call bounded by an object type and
/// `index` a literal key.
fn constraint_property(
    object: &Type,
    index: &Type,
    constraints: &BTreeMap<String, Type>,
) -> Option<Type> {
    let Type::TypeVar(name) = object.peel() else {
        return None;
    };
    let Type::Object { fields, .. } = constraints.get(name)?.peel() else {
        return None;
    };
    let Type::StringLiteral(key) = index.peel() else {
        return None;
    };
    fields.get(key).map(|field| field.ty.clone())
}

/// A concrete union arm offers only a fallback candidate. Constrained
/// parameters decide whether it fits after their dependent bounds resolve.
fn bind_unconstrained_union_fallbacks(
    sub: &mut TypeParamSubstitution,
    parameters: &crate::GenericParameters,
) {
    let names: Vec<_> = parameters
        .iter()
        .filter(|name| !parameters.constraints.contains_key(*name))
        .cloned()
        .collect();
    sub.bind_whole_union_fallbacks_named(&names);
}

/// The type parameters a context-sensitive callback fixes by typing a
/// parameter of its own (see `type_params_bindable_by_later_arguments`), and the
/// parameters that callbacks are passed for.
struct FixedByCallbacks<'a> {
    names: &'a std::collections::BTreeSet<String>,
    callback_params: &'a [&'a Type],
}

impl FixedByCallbacks<'_> {
    /// Whether the fresh literals passed for `name` widen. tsc widens the
    /// candidates of a type parameter it fixes before a callback's parameter
    /// when every candidate was inferred at the top level of a parameter:
    /// `iterate((x) => x + 1, c ? 1 : 2)` binds `number`. So every parameter
    /// mentioning `name` either is it at the top level or is a callback's
    /// parameter that mentions it only inside function types.
    fn widens(&self, name: &str, mentioning: &[&Type]) -> bool {
        self.names.contains(name)
            && mentioning.iter().all(|param| {
                top_level_type_params(param).contains(&name)
                    || (self.callback_params.contains(param)
                        && mentions_only_in_functions(param, name))
            })
    }
}

/// Whether every mention of type parameter `name` in `ty` is inside a
/// function type, so a value of `ty` gives no candidate for it but a
/// function's.
fn mentions_only_in_functions(ty: &Type, name: &str) -> bool {
    match ty.peel() {
        Type::Function { .. } => true,
        Type::TypeVar(var) => var != name,
        Type::Union(members) => members
            .iter()
            .all(|member| mentions_only_in_functions(member, name)),
        Type::Object { fields, index, .. } => {
            index.is_none()
                && fields
                    .values()
                    .all(|field| mentions_only_in_functions(&field.ty, name))
        }
        other => !super::expr::mentions_type_var(other, &|var| var == name),
    }
}

/// Whether `arg` is a literal type `param` names as a member of its union
/// (`"x"` for `T | U | "x"`): tsc matches it there before widening it, so
/// it stays a `"x"`.
fn is_literal_member_of(arg: &Type, param: &Type) -> bool {
    arg.literal_base().is_some()
        && matches!(param.peel(), Type::Union(members) if members.iter().any(|member| member.peel() == arg.peel()))
}

/// The type field `name` of an object literal is expected to have, from the
/// expected type's own field or the index signature that applies to it.
fn expected_field_hint(
    name: &str,
    expected_fields: Option<&BTreeMap<String, crate::ObjectField>>,
    expected_indexes: &[crate::IndexSignature],
    types: super::assignable::TypeResolver<'_>,
) -> Option<Type> {
    // An optional field also takes `undefined`; a record key's value doesn't.
    expected_fields
        .and_then(|fields| fields.get(name))
        .map(crate::ObjectField::read_ty)
        .or_else(|| {
            super::records::applicable_index(expected_indexes, &types, |index| {
                crate::property_keys::matches_name(&index.key, name, types.limits)
            })
            .map(|index| *index.value)
        })
}

/// Whether `inner` lies within `outer`.
fn span_contains(outer: Span, inner: Span) -> bool {
    outer.file == inner.file && outer.start <= inner.start && inner.end <= outer.end
}

/// The type parameters `ty` is, alone or as a member of a union.
fn top_level_type_params(ty: &Type) -> Vec<&str> {
    match ty.peel() {
        Type::Union(members) => members.iter().filter_map(type_param_name).collect(),
        other => type_param_name(other).into_iter().collect(),
    }
}

fn type_param_name(ty: &Type) -> Option<&str> {
    match ty.peel() {
        Type::TypeVar(name) => Some(name),
        _ => None,
    }
}

/// How many interfaces one literal argument's hint expands at most per pass
/// of [`expand_hint_interfaces`], apart from the first pass, which may also
/// expand as many again at the top union level. Interfaces that name each
/// other in their fields expand along every order of them, so without a
/// bound the hint grows factorially, and checking a literal against a large
/// structural hint takes time in proportion to its size; a literal's hint
/// needs few levels in practice.
const MAX_HINT_INTERFACE_EXPANSIONS: usize = 64;

/// How many unions deep one literal argument's hint expands at most.
const MAX_HINT_UNION_DEPTH: usize = 8;

/// The state of one [`expand_inferred_interfaces`] walk.
struct InterfaceExpansion {
    /// The interfaces being expanded, outermost first.
    expanding: Vec<crate::MangledName>,
    /// How many more interfaces may expand under `max_union_depth` unions.
    remaining_at_max_depth: usize,
    /// How many more interfaces may expand under fewer unions.
    remaining_shallower: usize,
    /// How many interfaces have expanded.
    expansion_count: usize,
    /// How many unions enclose the type being expanded.
    union_depth: usize,
    /// How many enclosing unions an interface may have and still expand.
    max_union_depth: usize,
    /// Whether an interface stayed as it is for want of budget.
    starved: bool,
    /// Whether an interface stayed as it is for being nested in more unions
    /// than `max_union_depth`.
    cut_at_union_depth: bool,
}

impl InterfaceExpansion {
    /// A walk that expands up to `remaining_at_max_depth` interfaces under
    /// `max_union_depth` unions, after those under fewer.
    fn new(max_union_depth: usize, remaining_at_max_depth: usize) -> Self {
        Self {
            expanding: Vec::new(),
            remaining_at_max_depth,
            remaining_shallower: MAX_HINT_INTERFACE_EXPANSIONS,
            expansion_count: 0,
            union_depth: 0,
            max_union_depth,
            starved: false,
            cut_at_union_depth: false,
        }
    }

    /// The budget an interface at the current union depth expands from.
    fn budget(&mut self) -> &mut usize {
        if self.union_depth < self.max_union_depth {
            &mut self.remaining_shallower
        } else {
            &mut self.remaining_at_max_depth
        }
    }

    /// Whether an interface at the current union depth may expand, noting
    /// when one may not.
    fn can_expand(&mut self) -> bool {
        let available = *self.budget() > 0;
        self.starved |= !available;
        available
    }

    /// Count an interface at the current union depth as expanded.
    fn spend(&mut self) {
        *self.budget() -= 1;
        self.expansion_count += 1;
    }
}

/// `ty` expanded by [`expand_inferred_interfaces`] through as many levels of
/// nested unions as the budget covers. Each pass re-expands what the pass
/// before did and gives the interfaces one union deeper the rest of
/// [`MAX_HINT_INTERFACE_EXPANSIONS`]; the passes stop once one runs out of
/// budget, cuts nothing at its depth, or leaves no budget for the next. So
/// the members of an outer union all expand before any member of a union
/// inside them: a wide union of interfaces that name it again
/// (`Lit<T> | Add<T> | …`) expands its own members rather than the first
/// member's descendants.
fn expand_hint_interfaces(
    ty: &Type,
    inferred_generics: &[String],
    types: super::assignable::TypeResolver,
) -> Type {
    let mut expansion = InterfaceExpansion::new(1, MAX_HINT_INTERFACE_EXPANSIONS);
    let mut deepest = expand_inferred_interfaces(ty, inferred_generics, types, &mut expansion);
    for max_union_depth in 2..=MAX_HINT_UNION_DEPTH {
        let remaining = MAX_HINT_INTERFACE_EXPANSIONS.saturating_sub(expansion.expansion_count);
        if expansion.starved || !expansion.cut_at_union_depth || remaining == 0 {
            break;
        }
        expansion = InterfaceExpansion::new(max_union_depth, remaining);
        deepest = expand_inferred_interfaces(ty, inferred_generics, types, &mut expansion);
    }
    deepest
}

/// `ty` with each data-only interface that names one of `inferred_generics`
/// replaced by its fields, through object fields and index values, array and
/// tuple elements and union members: the positions a literal's own fields and
/// elements take their hints from. An interface stays as it is when met again inside its
/// own fields (so a recursive one expands once), when more unions than the
/// walk allows enclose it, or once the walk has used its budget.
fn expand_inferred_interfaces(
    ty: &Type,
    inferred_generics: &[String],
    types: super::assignable::TypeResolver,
    expansion: &mut InterfaceExpansion,
) -> Type {
    let expand = |inner: &Type, expansion: &mut InterfaceExpansion| {
        expand_inferred_interfaces(inner, inferred_generics, types, expansion)
    };
    match ty.peel() {
        interface @ Type::InterfaceRef { mangled, .. }
            if !expansion.expanding.contains(mangled)
                && super::expr::mentions_type_var(interface, &|var| {
                    inferred_generics.iter().any(|name| name == var)
                }) =>
        {
            if expansion.union_depth > expansion.max_union_depth {
                expansion.cut_at_union_depth = true;
                return ty.clone();
            }
            if !expansion.can_expand() {
                return ty.clone();
            }
            let Some(shape) = super::assignable::expand_interface_data_shape(interface, types)
            else {
                return ty.clone();
            };
            expansion.spend();
            expansion.expanding.push(mangled.clone());
            let expanded = expand(&shape, expansion);
            expansion.expanding.pop();
            expanded
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => Type::Object {
            more_indexes: more_indexes
                .iter()
                .map(|index| index.map_types(|value| expand(value, expansion)))
                .collect(),
            fields: fields
                .iter()
                .map(|(name, field)| {
                    let ty = expand(&field.ty, expansion);
                    (
                        name.clone(),
                        crate::types::ObjectField {
                            ty,
                            ..field.clone()
                        },
                    )
                })
                .collect(),
            index: index
                .as_ref()
                .map(|index| index.map_types(|value| expand(value, expansion))),
        },
        Type::Array(element) => Type::Array(Box::new(expand(element, expansion))),
        Type::Tuple(elements) => Type::Tuple(elements.map(|element| expand(element, expansion))),
        Type::Union(members) => {
            expansion.union_depth += 1;
            let expanded = members
                .iter()
                .map(|member| expand(member, expansion))
                .collect();
            expansion.union_depth -= 1;
            Type::union(expanded)
        }
        _ => ty.clone(),
    }
}

/// The function type a parameter holds: itself through aliases, or the one
/// function member of a union such as `((x: T) => U) | null`.
fn function_part(ty: &Type) -> Option<&Type> {
    match ty.peel() {
        function @ Type::Function { .. } => Some(function),
        Type::Union(members) => {
            let mut functions = members
                .iter()
                .map(Type::peel)
                .filter(|member| matches!(member, Type::Function { .. }));
            let function = functions.next()?;
            functions.next().is_none().then_some(function)
        }
        _ => None,
    }
}

/// Bind the type parameters a deferred callback's parameters take that no
/// other argument inferred to their whole-union fallback, or to `unknown`
/// when there is none, as tsc fixes them before typing the callback:
/// `Array.from({ length: 3 }, (_, i) => i)` types `_` as `unknown`.
fn fix_callback_parameters(sub: &mut TypeParamSubstitution, param_ty: &Type, inferred: &[String]) {
    for name in inferred {
        if takes_in_callback(param_ty, name) && sub.get(name).is_none() {
            let fixed = sub.whole_union_fallback(name).cloned();
            sub.insert(name.clone(), fixed.unwrap_or(Type::Unknown));
        }
    }
}

/// Whether the callback `param_ty` describes takes the type parameter `name`
/// in one of its parameters.
fn takes_in_callback(param_ty: &Type, name: &str) -> bool {
    let Some(Type::Function { params, .. }) = function_part(param_ty) else {
        return false;
    };
    params
        .iter()
        .any(|param| super::expr::mentions_type_var(param, &|var| var == name))
}

/// An object or tuple literal argument whose slots, its fields or elements,
/// bind a generic call's type parameters one at a time, for the callback slots
/// typed after them.
pub(crate) struct LiteralArgumentInference {
    literal: ExprId,
    /// The parameter's slots in terms of the type parameters, keyed by field
    /// name or by element index (`"0"`, `"1"`, …).
    slots: std::collections::BTreeMap<String, crate::ObjectField>,
    sub: TypeParamSubstitution,
    /// Type parameters a callback slot bound to just their whole-union
    /// fallback, left unbound so a later slot may bind them; see
    /// [`TypeParamSubstitution::unbind_fallback_echoes`].
    fallback_echoes: Vec<String>,
}

/// A coarse category of value, used to skip the union members a call's result
/// can never be (a function result and `null`). `Uint8Array` is a primitive
/// here: no generic result type can be one.
#[derive(Clone, Copy, PartialEq)]
enum ShapeKind {
    Function,
    /// An object, interface, class instance, array or tuple.
    Structured,
    Primitive,
    /// A type parameter, `unknown`, an error: anything.
    Any,
}

impl ShapeKind {
    fn of(ty: &Type) -> Self {
        match ty.peel() {
            Type::Function { .. } => Self::Function,
            // An array is assignable to an interface or object type of the
            // fields it has (`{ length: number }`), so it is one kind with them.
            Type::Object { .. }
            | Type::InterfaceRef { .. }
            | Type::ClassRef { .. }
            | Type::Array(_)
            | Type::Tuple(_) => Self::Structured,
            Type::Number
            | Type::NumberLiteral(_)
            | Type::BigInt
            | Type::BigIntLiteral(_)
            | Type::String
            | Type::StringLiteral(_)
            | Type::Uint8Array
            | Type::Boolean
            | Type::BooleanLiteral(_)
            | Type::NumberEnum { .. }
            | Type::StringEnum { .. }
            | Type::Null
            | Type::Undefined
            | Type::Void
            | Type::Never => Self::Primitive,
            _ => Self::Any,
        }
    }

    fn could_be(self, other: Self) -> bool {
        self == other || self == Self::Any || other == Self::Any
    }
}

/// The type parameter `T` of a parameter that takes an array as `T[]`, alone,
/// `readonly`, or as the one array member of a union (`Array.from`'s source).
fn array_element_type_var(param: &Type) -> Option<&str> {
    match param.peel() {
        Type::Union(members) => {
            let mut vars = members.iter().filter_map(element_type_var);
            let first = vars.next()?;
            vars.next().is_none().then_some(first)
        }
        _ => element_type_var(param),
    }
}

fn element_type_var(ty: &Type) -> Option<&str> {
    match ty.peel() {
        Type::Array(element) => match element.peel() {
            Type::TypeVar(name) => Some(name.as_str()),
            _ => None,
        },
        Type::Readonly(inner) => element_type_var(inner),
        _ => None,
    }
}

/// Whether a call's expected result type is worth binding its type parameters
/// from before the arguments are inferred. `unknown` is not: every type is
/// assignable to it, so binding a parameter to it first would hide what the
/// arguments say (`console.log(xs.reduce((a, b) => a + b, 0))` would type `a`
/// as `unknown`). It only fills the parameters the arguments leave unbound.
fn pins_type_parameters(want: &Type) -> bool {
    // An enclosing call's own unbound type parameter (`use(first(1, 2))`,
    // `T | null` for `orNull(first(1, 2))`, or `a[]` for
    // `f2(Array.from([]), …)`) says nothing yet, and binding to it would
    // leak it into this call's result.
    !matches!(want.peel(), Type::Error | Type::Unknown)
        && !super::expr::type_contains_type_var(want)
}

/// Bind every type parameter inference left unsolved to `fallback`, so the call
/// resolves at a default rather than erroring as uninferable. Already-bound
/// parameters keep what inference gave them.
fn bind_remaining(
    sub: &mut crate::typechecker::type_param_substitution::TypeParamSubstitution,
    generics: &[String],
    fallback: Type,
    limits: &TypeLimits,
) -> Result<(), TypeTooLarge> {
    if let Err(unbound) = sub.resolve_all(generics, limits)? {
        for name in unbound {
            sub.insert(name, fallback.clone());
        }
    }
    Ok(())
}

/// Whether `ty` is the type parameter `name` or a union with it directly as a
/// member (`T | number`): a value given for a field of that type may be a
/// candidate for `name`.
fn is_or_has_type_var(ty: &Type, name: &str) -> bool {
    let is_var = |ty: &Type| matches!(ty.peel(), Type::TypeVar(var) if var == name);
    match ty.peel() {
        Type::Union(members) => members.iter().any(is_var),
        _ => is_var(ty),
    }
}

/// Whether a `new` in a field declared `ty` takes type arguments from the
/// type parameters `ty` mentions: `Map<K, number>` does; a bare `T` gives it
/// nothing to take, and a type with no type parameter is the same whatever
/// the fields before it bound.
fn builds_from_type_parameters(ty: &Type) -> bool {
    !matches!(ty.peel(), Type::TypeVar(_)) && super::expr::type_contains_type_var(ty)
}

/// Whether a property name is a canonical array index, such as `"0"` or `"12"`.
fn is_array_index(name: &str) -> bool {
    name.parse::<u32>()
        .is_ok_and(|index| index != u32::MAX && index.to_string() == name)
}

/// Whether an `undefined` element fits `ty`. A type parameter doesn't count,
/// unlike in `type_admits_undefined`: the caller may instantiate it with a
/// type that can't hold `undefined`.
fn admits_undefined(ty: &Type) -> bool {
    let holds_undefined =
        |ty: &Type| matches!(ty.peel(), Type::Undefined | Type::Void | Type::Unknown);
    match ty.peel() {
        Type::Error => true,
        Type::Union(members) => members.iter().any(holds_undefined),
        other => holds_undefined(other),
    }
}

/// The signature a `flatMap` call was inferred with (see
/// `Inferer::infer_flat_map_call`).
pub(super) enum FlatMapAttempt {
    ReturningArrays,
    Declared,
}

fn errors(diagnostics: &[crate::Diagnostic]) -> impl Iterator<Item = &crate::Diagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == crate::Severity::Error)
}

/// `flatMap`'s signature with a callback that returns the writable array of the
/// `U | readonly U[]` it declares.
fn with_callback_returning_an_array(sig: &MethodSig) -> Option<MethodSig> {
    let mut sig = sig.clone();
    let Type::Function { ret, .. } = &mut sig.params.first_mut()?.ty else {
        return None;
    };
    let Type::Union(results) = ret.as_ref() else {
        return None;
    };
    let array = results
        .iter()
        .map(Type::peel)
        .find(|result| matches!(result, Type::Array(_)))?
        .clone();
    **ret = array;
    Some(sig)
}

/// `want`, or one member of it, without its own `readonly` when the call
/// returns a fresh mutable collection (`Array.of()`, `new Set()`), which a
/// `readonly` slot accepts: unifying the two as they stand fails on the dropped
/// `readonly`. A bare type parameter result keeps `want` whole, so it binds as
/// readonly.
fn writable_view_for(ret: &Type, want: &Type) -> Type {
    match want.peel_preserving_readonly() {
        Type::Readonly(inner)
            if !ret.is_readonly_array() && !matches!(ret.peel(), Type::TypeVar(_)) =>
        {
            (**inner).clone()
        }
        _ => want.clone(),
    }
}

pub(super) fn instantiate_method_signature(
    signature: &crate::MethodSig,
    bindings: &BTreeMap<String, Type>,
    limits: &crate::type_size::TypeLimits,
) -> Result<crate::MethodSig, crate::type_size::TypeTooLarge> {
    let substitute = |candidate: &mut crate::MethodSig| {
        let bindings: BTreeMap<_, _> = bindings
            .iter()
            .filter(|(name, _)| !candidate.generics.names.contains(name))
            .map(|(name, ty)| (name.clone(), ty.clone()))
            .collect();
        candidate.try_map_types(|ty| substitute_typevars(ty, &bindings, limits))
    };
    let mut result = signature.clone();
    result.overloads.clear();
    substitute(&mut result)?;
    for mut candidate in signature.signatures().skip(1) {
        substitute(&mut candidate)?;
        result.append_signatures(candidate);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitute_typevars_replaces_top_level_typevar() {
        let mut bindings: BTreeMap<String, Type> = BTreeMap::new();
        bindings.insert("T".into(), Type::Number);
        let out = substitute_typevars(
            &Type::TypeVar("T".into()),
            &bindings,
            &crate::type_size::TypeLimits::default(),
        )
        .unwrap();
        assert_eq!(out, Type::Number);
    }

    #[test]
    fn substitute_typevars_recurses_into_nested_constructors() {
        let mut bindings: BTreeMap<String, Type> = BTreeMap::new();
        bindings.insert("T".into(), Type::String);
        let arr = Type::Array(Box::new(Type::TypeVar("T".into())));
        let out =
            substitute_typevars(&arr, &bindings, &crate::type_size::TypeLimits::default()).unwrap();
        assert_eq!(out, Type::Array(Box::new(Type::String)));
        let func = Type::Function {
            generics: Default::default(),
            params: vec![Type::TypeVar("T".into())],
            ret: Box::new(Type::TypeVar("T".into())),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        let out = substitute_typevars(&func, &bindings, &crate::type_size::TypeLimits::default())
            .unwrap();
        assert_eq!(
            out,
            Type::Function {
                generics: Default::default(),
                params: vec![Type::String],
                ret: Box::new(Type::String),
                predicate: None,
                has_rest: false,
                optional: 0,
            }
        );
    }

    #[test]
    fn substitute_typevars_leaves_unbound_names_alone() {
        let mut bindings: BTreeMap<String, Type> = BTreeMap::new();
        bindings.insert("T".into(), Type::Number);
        let out = substitute_typevars(
            &Type::TypeVar("U".into()),
            &bindings,
            &crate::type_size::TypeLimits::default(),
        )
        .unwrap();
        assert_eq!(out, Type::TypeVar("U".into()));
    }

    #[test]
    fn substitute_typevars_charges_each_copy_of_a_binding() {
        crate::compiler_thread::on_test_stack(
            substitute_typevars_charges_each_copy_of_a_binding_inner,
        );
    }

    fn substitute_typevars_charges_each_copy_of_a_binding_inner() {
        use crate::compiler_limits::{MAX_TYPE_DEPTH, MAX_TYPE_NODES};
        use crate::type_size::{TypeLimits, TypeTooLarge};
        let pair = Type::Tuple(vec![Type::TypeVar("T".into()), Type::TypeVar("T".into())].into());
        let limits = TypeLimits::default();
        // The tuple itself plus two copies of the binding, each a tuple of
        // numbers: MAX_TYPE_NODES - 1 nodes, then MAX_TYPE_NODES + 1.
        let half = Type::Tuple(vec![Type::Number; (MAX_TYPE_NODES / 2 - 2) as usize].into());
        let bindings = BTreeMap::from([("T".to_string(), half)]);
        assert!(substitute_typevars(&pair, &bindings, &limits).is_ok());
        let over = Type::Tuple(vec![Type::Number; (MAX_TYPE_NODES / 2 - 1) as usize].into());
        let bindings = BTreeMap::from([("T".to_string(), over)]);
        assert_eq!(
            substitute_typevars(&pair, &bindings, &limits),
            Err(TypeTooLarge::Nodes)
        );
        let deep = (1..MAX_TYPE_DEPTH).fold(Type::Number, |inner, _| Type::Array(Box::new(inner)));
        let bindings = BTreeMap::from([("T".to_string(), deep)]);
        assert_eq!(
            substitute_typevars(&pair, &bindings, &limits),
            Err(TypeTooLarge::Depth)
        );
    }

    use super::super::test_support::{run, run_clean};
    use crate::{ExprId, PackageDeclaration, Param, StmtId, TypedAst, TypedStmtKind, ValueKind};

    fn last_call_resolved_ty(ta: &TypedAst) -> Type {
        for &id in ta.top_level_statements.iter().rev() {
            if let TypedStmtKind::AssignGlobal { value, .. } = &ta.try_stmt(id).unwrap().kind {
                return ta.try_expr(*value).unwrap().ty.clone();
            }
        }
        panic!("no top-level let/const init found");
    }

    #[test]
    fn hof_map_infers_return_with_defaulted_callback_parameter() {
        let (ta, diags) = run(r#"
            function addDefault(value: number, index: number = 100): number {
                return value + index;
            }
            let result = [1, 2, 3].map(addDefault);
            "#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(
            last_call_resolved_ty(&ta),
            Type::Array(Box::new(Type::Number))
        );
    }

    #[test]
    fn hof_map_infers_return_with_wider_callback_parameter() {
        let (ta, diags) = run(r#"
            function describe(value: number | null): string { return "value"; }
            let result = [1, 2, 3].map(describe);
            "#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(
            last_call_resolved_ty(&ta),
            Type::Array(Box::new(Type::String))
        );
    }

    #[test]
    fn hof_map_rejects_narrower_callback_parameter() {
        let (_, diags) = run(r#"
            function describe(value: number): string { return "value"; }
            let values: (number | null)[] = [1, null];
            let result = values.map(describe);
            "#);
        assert!(
            !diags.is_empty(),
            "narrow callback must reject nullable inputs"
        );
    }

    #[test]
    fn hof_map_typechecks_closure_arg() {
        let (ta, diags) = run(r#"
            function map<T, U>(arr: T[], fn: (x: T) => U): U[] {
                return [];
            }
            let result = map([1, 2, 3], (x: number): string => x.toString());
            "#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let ty = last_call_resolved_ty(&ta);
        assert_eq!(
            ty,
            Type::Array(Box::new(Type::String)),
            "expected string[], got {ty:?}",
        );
    }

    #[test]
    fn hof_filter_typechecks_predicate() {
        let (ta, diags) = run(r#"
            function filter<T>(arr: T[], pred: (x: T) => boolean): T[] {
                return [];
            }
            let result = filter(["a", "b"], (x: string): boolean => x === "a");
            "#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let ty = last_call_resolved_ty(&ta);
        assert_eq!(ty, Type::Array(Box::new(Type::String)));
    }

    #[test]
    fn hof_reduce_typechecks_with_accumulator() {
        let (ta, diags) = run(r#"
            function reduce<T, U>(arr: T[], fn: (acc: U, x: T) => U, init: U): U {
                return init;
            }
            let result = reduce([1, 2, 3], (acc: number, x: number): number => acc + x, 0);
            "#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let ty = last_call_resolved_ty(&ta);
        assert_eq!(ty, Type::Number);
    }

    #[test]
    fn hof_bidirectional_return_seeds_t_from_lhs_annotation() {
        let (ta, diags) = run(r#"
            function none<T>(): T[] {
                return [];
            }
            let result: number[] = none();
            "#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let ty = last_call_resolved_ty(&ta);
        assert_eq!(ty, Type::Array(Box::new(Type::Number)));
    }

    fn collect_gps(ty: &Type, out: &mut Vec<u32>) {
        match ty {
            Type::GenericParam { id, .. } => out.push(*id),
            Type::Array(elem) => collect_gps(elem, out),
            Type::Function { params, ret, .. } => {
                for p in params {
                    collect_gps(p, out);
                }
                collect_gps(ret, out);
            }
            Type::Object { fields, .. } => {
                for v in fields.values() {
                    collect_gps(&v.ty, out);
                }
            }
            _ => {}
        }
    }

    fn collect_body_expr_types(ta: &TypedAst, stmt_id: StmtId, out: &mut Vec<Type>) {
        let stmt = ta.try_stmt(stmt_id).unwrap();
        match &stmt.kind {
            TypedStmtKind::Block(children) => {
                for &c in children {
                    collect_body_expr_types(ta, c, out);
                }
            }
            TypedStmtKind::Let { value, .. }
            | TypedStmtKind::Const { value, .. }
            | TypedStmtKind::AssignLocal { value, .. }
            | TypedStmtKind::AssignGlobal { value, .. } => {
                collect_expr_types(ta, *value, out);
            }
            TypedStmtKind::AssignField {
                receiver, value, ..
            } => {
                collect_expr_types(ta, *receiver, out);
                collect_expr_types(ta, *value, out);
            }
            TypedStmtKind::SuperSet { value, .. } => {
                collect_expr_types(ta, *value, out);
            }
            TypedStmtKind::AssignIndex {
                receiver,
                index,
                value,
                ..
            } => {
                collect_expr_types(ta, *receiver, out);
                collect_expr_types(ta, *index, out);
                collect_expr_types(ta, *value, out);
            }
            TypedStmtKind::Return(Some(e)) | TypedStmtKind::Expr(e) => {
                collect_expr_types(ta, *e, out);
            }
            TypedStmtKind::Return(None) => {}
            TypedStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                collect_expr_types(ta, *condition, out);
                collect_body_expr_types(ta, *then_block, out);
                if let Some(eb) = else_block {
                    collect_body_expr_types(ta, *eb, out);
                }
            }
            TypedStmtKind::While { condition, body } => {
                collect_expr_types(ta, *condition, out);
                collect_body_expr_types(ta, *body, out);
            }
            TypedStmtKind::For {
                init,
                condition,
                update,
                body,
            } => {
                for i in init {
                    collect_body_expr_types(ta, *i, out);
                }
                if let Some(c) = condition {
                    collect_expr_types(ta, *c, out);
                }
                if let Some(u) = update {
                    collect_body_expr_types(ta, *u, out);
                }
                collect_body_expr_types(ta, *body, out);
            }
            TypedStmtKind::ForOf { iter, body, .. } => {
                collect_expr_types(ta, *iter, out);
                collect_body_expr_types(ta, *body, out);
            }
            TypedStmtKind::DoWhile { body, condition } => {
                collect_body_expr_types(ta, *body, out);
                collect_expr_types(ta, *condition, out);
            }
            TypedStmtKind::Switch {
                discriminant,
                cases,
                default,
                ..
            } => {
                collect_expr_types(ta, *discriminant, out);
                for comparison in cases
                    .iter()
                    .flat_map(crate::TypedSwitchCase::label_comparisons)
                {
                    collect_expr_types(ta, comparison, out);
                }
                for case in cases {
                    collect_body_expr_types(ta, case.body, out);
                }
                if let Some(d) = default {
                    collect_body_expr_types(ta, *d, out);
                }
            }
            TypedStmtKind::Break | TypedStmtKind::Continue | TypedStmtKind::ReboxLocal { .. } => {}
            TypedStmtKind::NarrowRegion { source, body, .. } => {
                collect_expr_types(ta, *source, out);
                collect_body_expr_types(ta, *body, out);
            }
            TypedStmtKind::Throw { value } => collect_expr_types(ta, *value, out),
            TypedStmtKind::Try {
                body,
                catches,
                finally,
            } => {
                collect_body_expr_types(ta, *body, out);
                for c in catches {
                    collect_body_expr_types(ta, c.body, out);
                }
                if let Some(f) = finally {
                    collect_body_expr_types(ta, *f, out);
                }
            }
        }
    }

    fn collect_expr_types(ta: &TypedAst, expr_id: ExprId, out: &mut Vec<Type>) {
        let expr = ta.try_expr(expr_id).unwrap();
        out.push(expr.ty.clone());
        match &expr.kind {
            crate::TypedExprKind::Binary { lhs, rhs, .. } => {
                collect_expr_types(ta, *lhs, out);
                collect_expr_types(ta, *rhs, out);
            }
            crate::TypedExprKind::Unary { operand, .. } => {
                collect_expr_types(ta, *operand, out);
            }
            crate::TypedExprKind::Call { args, .. } | TypedExprKind::VirtualCall { args, .. } => {
                for a in args {
                    collect_expr_types(ta, *a, out);
                }
            }
            crate::TypedExprKind::CallClosure {
                receiver,
                type_args: _,
                callee,
                args,
            } => {
                collect_expr_types(ta, *callee, out);
                if let Some(receiver) = receiver {
                    collect_expr_types(ta, *receiver, out);
                }
                for a in args {
                    collect_expr_types(ta, *a, out);
                }
            }
            crate::TypedExprKind::IntrinsicCall { args, .. } => {
                for a in args {
                    collect_expr_types(ta, *a, out);
                }
            }
            crate::TypedExprKind::FieldAccess { receiver, .. } => {
                collect_expr_types(ta, *receiver, out);
            }
            crate::TypedExprKind::IndexAccess { receiver, index } => {
                collect_expr_types(ta, *receiver, out);
                collect_expr_types(ta, *index, out);
            }
            crate::TypedExprKind::ObjectLiteral { members, .. } => {
                for member in members {
                    for expression in member.expressions() {
                        collect_expr_types(ta, expression, out);
                    }
                }
            }
            crate::TypedExprKind::ArrayLiteral { elements, .. } => {
                for e in elements {
                    collect_expr_types(ta, e.expr_id(), out);
                }
            }
            _ => {}
        }
    }

    fn nth_function(ta: &TypedAst, n: usize) -> &crate::TypedFunction {
        &ta.functions[n]
    }

    #[test]
    fn generic_params_erased_to_typevar_after_inference() {
        let ta = run_clean(
            r#"
            function f<T>(x: T): T {
                let y: T = x;
                return y;
            }
            "#,
        );
        let defs = PackageDeclaration::from_typed_ast(&ta);
        let f = defs.values.get("f").expect("f registered");
        match &f.kind {
            ValueKind::Function {
                generics,
                params,
                ret,
                ..
            } => {
                assert_eq!(generics.names, vec!["T".to_string()]);
                assert_eq!(
                    params,
                    &vec![Param::new("x", Type::TypeVar("T".to_string()))]
                );
                assert_eq!(*ret, Type::TypeVar("T".to_string()));
            }
            other => panic!("expected ValueKind::Function, got {other:?}"),
        }
        let f = nth_function(&ta, 0);
        let typed_params = &f.params;
        let typed_ret = f.return_type.clone();
        let body = f.body;
        for p in typed_params {
            assert!(
                matches!(p.ty, Type::TypeVar(_)),
                "param `{}`: expected TypeVar, got {:?}",
                p.name.name,
                p.ty,
            );
        }
        assert!(
            matches!(typed_ret, Type::TypeVar(_)),
            "return: expected TypeVar, got {typed_ret:?}",
        );
        let mut body_tys = Vec::new();
        collect_body_expr_types(&ta, body, &mut body_tys);
        let saw_typevar = body_tys.iter().any(|t| matches!(t, Type::TypeVar(_)));
        assert!(
            saw_typevar,
            "body should contain TypeVar after erasure, got {body_tys:?}"
        );
        let mut gp_ids = Vec::new();
        for t in &body_tys {
            collect_gps(t, &mut gp_ids);
        }
        assert!(
            gp_ids.is_empty(),
            "body should have no GenericParam after erasure, got ids {gp_ids:?}"
        );
    }

    #[test]
    fn cross_scope_generic_bodies_have_no_gp_after_erasure() {
        let ta = run_clean(
            r#"
            function inner<U>(y: U): U { return y; }
            function outer<T>(x: T): T { return inner(x); }
            "#,
        );
        let defs = PackageDeclaration::from_typed_ast(&ta);
        for fn_name in ["inner", "outer"] {
            match &defs.values.get(fn_name).unwrap().kind {
                ValueKind::Function { params, ret, .. } => {
                    for p in params {
                        assert!(
                            matches!(p.ty, Type::TypeVar(_)),
                            "{fn_name}'s param should be TypeVar, got {:?}",
                            p.ty,
                        );
                    }
                    assert!(
                        matches!(ret, Type::TypeVar(_)),
                        "{fn_name}'s ret should be TypeVar, got {ret:?}"
                    );
                }
                _ => panic!(),
            }
        }
        for n in 0..2 {
            let body = nth_function(&ta, n).body;
            let mut body_tys = Vec::new();
            collect_body_expr_types(&ta, body, &mut body_tys);
            let mut gp_ids = Vec::new();
            for t in &body_tys {
                collect_gps(t, &mut gp_ids);
            }
            assert!(
                gp_ids.is_empty(),
                "function #{n}'s body has GenericParam ids {gp_ids:?} after erasure",
            );
        }
    }

    #[test]
    fn conflict_diagnostic_uses_real_names_not_garbled() {
        let (_, diags) = run(r#"
            function pair<T>(a: T, b: T): T { return a; }
            function main(): void {
                pair(1, "x");
            }
            "#);
        assert!(!diags.is_empty(), "expected at least one diagnostic");
        let saw_clean = diags.iter().any(|d| {
            d.message.contains("'1'") && d.message.contains("'\"x\"'") && !d.message.contains("'T'")
        });
        assert!(
            saw_clean,
            "expected clean conflict diagnostic, got: {diags:#?}",
        );
    }

    #[test]
    fn cross_scope_gp_assignment_rejects_with_clean_message() {
        let (_, diags) = run(r#"
            function identity<T>(x: T): T { return x; }
            function bar<T, U>(y: U): void {
                const x: T = identity(y);
            }
            "#);
        assert!(
            !diags.is_empty(),
            "expected rejection of cross-GP assignment"
        );
        let saw_clean = diags.iter().any(|d| {
            d.message.contains('T')
                && d.message.contains('U')
                && !d.help.iter().any(|line| {
                    line.contains("`T`, cannot bind to `T`")
                        || line.contains("`T` already bound to `T`")
                })
        });
        assert!(
            saw_clean,
            "expected clean cross-GP diagnostic mentioning both T and U, got: {diags:#?}",
        );
    }

    #[test]
    fn resolve_all_treats_self_binding_as_unbound() {
        use crate::typechecker::type_param_substitution::TypeParamSubstitution;
        let mut sub = TypeParamSubstitution::new();
        sub.insert("T".to_string(), Type::TypeVar("T".to_string()));
        let result = sub
            .resolve_all(&["T".to_string()], &crate::type_size::TypeLimits::default())
            .unwrap();
        assert!(
            result.is_err(),
            "self-binding T → TypeVar(T) should be reported as unbound; got {result:?}",
        );
    }

    #[test]
    fn array_map_infers_method_level_generic_from_closure() {
        let (ta, diags) = run(r#"
            function main(): void {
                const xs = [1, 2, 3].map((x: number): number => x);
            }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected block body");
        };
        let TypedStmtKind::Const { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected const");
        };
        assert_eq!(*ty, Type::Array(Box::new(Type::Number)));
    }

    #[test]
    fn array_map_with_explicit_method_type_arg() {
        let (ta, diags) = run(r#"
            function main(): void {
                const xs = [1, 2, 3].map<number>((x: number): number => x);
            }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected block body");
        };
        let TypedStmtKind::Const { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected const");
        };
        assert_eq!(*ty, Type::Array(Box::new(Type::Number)));
    }

    #[test]
    fn array_map_explicit_type_arg_arity_mismatch_diagnoses() {
        let (_, diags) = run(r#"
            function main(): void {
                const xs = [1].map<number, string>((x: number): number => x);
            }
            "#);
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Expected 1 type arguments, but got 2.")),
            "expected type-arg arity diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn array_map_with_user_typed_closure_returns_inferred_array() {
        let (ta, diags) = run(r#"
            function main(): void {
                const xs = [{x: 1}, {x: 2}].map(
                    (o: { x: number }): number => o.x
                );
            }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected block body");
        };
        let TypedStmtKind::Const { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected const");
        };
        assert_eq!(*ty, Type::Array(Box::new(Type::Number)));
    }

    #[test]
    fn user_interface_method_generic_typechecks() {
        let (_, diags) = run(r#"
            interface Box<T> {
                map<U>(fn: (x: T) => U): U;
            }
            function main(): void {}
            "#);
        assert!(
            diags.is_empty(),
            "expected clean typecheck of user method-generic interface, got: {diags:?}",
        );
    }

    #[test]
    fn method_generic_shadowing_interface_generic_diagnoses() {
        let (_, diags) = run(r#"
            interface Foo<T> {
                f<T>(): T;
            }
            function main(): void {}
            "#);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("method generic `T` shadows interface generic `T`")),
            "expected shadowing diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn array_reduce_infers_u_from_init_arg() {
        let (ta, diags) = run(r#"
            function main(): void {
                let nums: number[] = [1, 2, 3];
                let sum = nums.reduce((acc, x) => acc + x, 0);
            }
            "#);
        assert!(
            diags.is_empty(),
            "expected reduce<U> to infer from init arg, got: {diags:?}",
        );
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected block body");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected let sum");
        };
        assert_eq!(*ty, Type::Number, "sum should infer as number");
    }

    #[test]
    fn array_reduce_infers_u_from_string_init() {
        let (_, diags) = run(r#"
            function main(): void {
                let words = ["a", "b"].reduce((acc, s) => acc + s, "");
            }
            "#);
        assert!(
            diags.is_empty(),
            "expected reduce<U> to infer U := string, got: {diags:?}",
        );
    }

    #[test]
    fn under_constrained_method_generic_is_unknown() {
        let (_, diags) = run(r#"
            interface Box<T> {
                empty<U>(): U[];
            }
            function go(b: Box<number>): void {
                const xs: unknown[] = b.empty();
            }
            "#);
        assert!(
            diags.is_empty(),
            "expected `U` to infer as `unknown`, got: {diags:?}"
        );
    }

    #[test]
    fn rest_param_accepts_zero_trailing_args() {
        let (_, diags) = run(r#"
            function sum(...n: number[]): number { return 0; }
            function main(): void { let x = sum(); }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
    }

    #[test]
    fn rest_param_accepts_many_trailing_args() {
        let (_, diags) = run(r#"
            function sum(...n: number[]): number { return 0; }
            function main(): void { let x = sum(1, 2, 3); }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
    }

    #[test]
    fn rest_param_rejects_mismatched_trailing_arg() {
        let (_, diags) = run(r#"
            function sum(...n: number[]): number { return 0; }
            function main(): void { let x = sum(1, "x"); }
            "#);
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("number") && d.message.contains("string")),
            "expected number-vs-string mismatch, got: {diags:?}",
        );
    }

    #[test]
    fn generic_rest_param_infers_element_type() {
        let (_, diags) = run(r#"
            function pack<T>(...xs: T[]): T[] { return xs; }
            function main(): void { let n = pack(1, 2, 3); let s = pack("a", "b"); }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
    }

    #[test]
    fn generic_rest_param_rejects_mixed_element_types() {
        let (_, diags) = run(r#"
            function pack<T>(...xs: T[]): T[] { return xs; }
            function main(): void { let x = pack(1, "a"); }
            "#);
        assert!(
            !diags.is_empty(),
            "expected conflict diagnostic for mixed types"
        );
    }

    #[test]
    fn fixed_plus_rest_accepts_mixed_args() {
        let (_, diags) = run(r#"
            function tag(label: string, ...vals: number[]): string { return label; }
            function main(): void {
                let a = tag("x");
                let b = tag("x", 1, 2);
            }
            "#);
        assert!(diags.is_empty(), "expected clean typecheck, got: {diags:?}");
    }

    #[test]
    fn fixed_plus_rest_requires_prefix_arg() {
        let (_, diags) = run(r#"
            function tag(label: string, ...vals: number[]): string { return label; }
            function main(): void { let x = tag(); }
            "#);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Expected at least 1 arguments, but got 0.")),
            "expected arity diagnostic with '+' form, got: {diags:?}",
        );
    }

    /// A wrong call is reported as if the callback could only return an array,
    /// unless the declared union only removes errors.
    #[test]
    fn flat_map_reports_the_more_exact_errors() {
        let not_a_string = "Type 'number' is not assignable to type 'string'.";
        let not_a_number = "Type 'string' is not assignable to type 'number'.";
        for (body, expected) in [
            (
                r#"const bad: string = x; return [x].map((y) => ({ kind: "a", v: y }));"#,
                vec![not_a_string],
            ),
            (
                r#"return [x].map((y) => ({ kind: "a", v: "bad" }));"#,
                vec![not_a_number],
            ),
            (
                r#"return [x].map((y) => ({ kind: "a", v: "bad", w: "bad" }));"#,
                vec![
                    not_a_number,
                    "Type 'string' is not assignable to type 'number | undefined'.",
                ],
            ),
            (
                r#"const bad: string = x; return x > 1 ? item(x) : [item(x)];"#,
                vec![not_a_string],
            ),
        ] {
            let (_, diags) = run(&format!(
                r#"
                type Item = {{ kind: "a"; v: number; w?: number }};
                function item(v: number): Item {{ return {{ kind: "a", v }}; }}
                function main(): void {{
                    const items: Item[] = [1].flatMap((x) => {{ {body} }});
                }}
                "#
            ));
            let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
            assert_eq!(messages, expected, "{body}");
        }
    }
}
