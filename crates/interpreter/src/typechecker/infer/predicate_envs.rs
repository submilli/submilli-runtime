//! Predicate-environment extraction for the narrowing engine.

use crate::compiler_error::CompilerFailure;
use crate::{ExprId, Ident, Span, Type, TypedExpr, TypedExprKind};

use super::assignable::{literal_to_type, literal_value_of};
use super::{Inferer, narrowing};

/// What testing an optional chain's result can say about the chain: `env`
/// proves each optional receiver present, and `result` is the chain's result
/// written as a plain read (`o?.a.b` as `o.a.b`) when that is a reference.
/// `null` is a `null` literal to compare receivers with.
struct ChainReceivers {
    env: narrowing::NarrowEnv,
    result: Option<ExprId>,
    null: ExprId,
}

pub(super) struct ReferencePathState {
    pub path: narrowing::ReferencePath,
    pub contains_getter: bool,
}

impl<'a> Inferer<'a> {
    pub(super) fn expr_to_reference_path(
        &self,
        expr: &TypedExpr,
    ) -> Result<Option<narrowing::ReferencePath>, crate::compiler_error::CompilerFailure> {
        self.kind_to_reference_path(&expr.kind)
    }

    pub(super) fn kind_to_reference_path(
        &self,
        kind: &crate::TypedExprKind,
    ) -> Result<Option<narrowing::ReferencePath>, crate::compiler_error::CompilerFailure> {
        let Some(state) = self.kind_to_reference_path_state(kind)? else {
            return Ok(None);
        };
        Ok((!state.contains_getter).then_some(state.path))
    }

    pub(super) fn kind_to_reference_path_state(
        &self,
        kind: &crate::TypedExprKind,
    ) -> Result<Option<ReferencePathState>, crate::compiler_error::CompilerFailure> {
        use crate::TypedExprKind;
        Ok(match kind {
            TypedExprKind::Sequence { stmts, .. } => Some(ReferencePathState {
                path: match self.sequence_binding_path(stmts)? {
                    Some(value) => value,
                    None => return Ok(None),
                },
                contains_getter: false,
            }),
            TypedExprKind::LocalRef { ident, .. } => {
                let Some(entry) = self.scopes.get(&ident.name) else {
                    return Ok(None);
                };
                Some(ReferencePathState {
                    path: narrowing::ReferencePath::root(narrowing::BindingId::Local {
                        name: ident.name.clone(),
                        decl_scope: entry.decl_scope,
                    }),
                    contains_getter: false,
                })
            }
            TypedExprKind::LocalNarrowRef { path, .. } => Some(ReferencePathState {
                path: path.clone(),
                contains_getter: false,
            }),
            // Guarding a nullable field before use — `if (this.inner !== null)`
            // — is the most common narrowing shape in class-based code, so
            // `this` roots a path like any other binding. `current_class` gates
            // it: a `this` outside an instance member is already a diagnostic,
            // and rooting a path there would have no type to rebuild from.
            TypedExprKind::This if self.current_class.is_some() => Some(ReferencePathState {
                path: narrowing::ReferencePath::root(narrowing::BindingId::This),
                contains_getter: false,
            }),
            TypedExprKind::GlobalRef { mangled, .. } => Some(ReferencePathState {
                path: narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled.clone())),
                contains_getter: false,
            }),
            TypedExprKind::FieldAccess {
                receiver,
                name,
                private_name: _,
            }
            | TypedExprKind::InterfacePropertyAccess { receiver, name, .. } => {
                let receiver_expr = self
                    .typed_ast
                    .try_expr(*receiver)
                    .map_err(crate::typechecker::arena_failure)?;
                let Some(mut state) = self.kind_to_reference_path_state(&receiver_expr.kind)?
                else {
                    return Ok(None);
                };
                state.contains_getter |=
                    self.receiver_type_has_getter(receiver_expr, &name.name)?;
                state
                    .path
                    .chain
                    .push(narrowing::PathElem::Field(name.name.clone()));
                Some(state)
            }
            TypedExprKind::IndexAccess { receiver, index } => {
                let receiver_expr = self
                    .typed_ast
                    .try_expr(*receiver)
                    .map_err(crate::typechecker::arena_failure)?;
                let Some(mut state) = self.kind_to_reference_path_state(&receiver_expr.kind)?
                else {
                    return Ok(None);
                };
                let Some(element) = self.index_path_elem(*index)? else {
                    return Ok(None);
                };
                let element = self
                    .constant_key_field(&element, &receiver_expr.ty)
                    .unwrap_or(element);
                state.path.chain.push(element);
                Some(state)
            }
            TypedExprKind::NonNullAssert { value } | TypedExprKind::Cast { value, .. } => self
                .kind_to_reference_path_state(
                    &self
                        .typed_ast
                        .try_expr(*value)
                        .map_err(crate::typechecker::arena_failure)?
                        .kind,
                )?,
            _ => None,
        })
    }

    /// The path element an index reads at: its literal value, or the binding
    /// holding it when that binding holds one value for its whole life.
    pub(super) fn index_path_elem(
        &self,
        index: ExprId,
    ) -> Result<Option<narrowing::PathElem>, crate::compiler_error::CompilerFailure> {
        let index_expr = self
            .typed_ast
            .try_expr(index)
            .map_err(crate::typechecker::arena_failure)?;
        if let Some(literal) = index_literal_value(&index_expr.kind) {
            return Ok(Some(narrowing::PathElem::Index(literal)));
        }
        let Some(state) = self.kind_to_reference_path_state(&index_expr.kind)? else {
            return Ok(None);
        };
        let root = state.path.root;
        if !state.path.chain.is_empty()
            || matches!(root, narrowing::BindingId::This)
            || self.constant_root_type(&root).is_none()
        {
            return Ok(None);
        }
        let kind = if is_property_key(&index_expr.ty) {
            narrowing::KeyKind::Property
        } else {
            narrowing::KeyKind::Element
        };
        Ok(Some(narrowing::PathElem::Key(root, kind)))
    }

    /// The field a string key names, when it is a literal or a constant holding
    /// one, and the receiver declares that field: TypeScript reads `o["a"]`, and
    /// `o[key]` after `const key = "a"`, as `o.a`, so a guard or write through
    /// either spelling is one through the other.
    fn constant_key_field(
        &self,
        element: &narrowing::PathElem,
        receiver_ty: &Type,
    ) -> Option<narrowing::PathElem> {
        let name = match element {
            narrowing::PathElem::Index(narrowing::LiteralValue::String(name)) => name.clone(),
            narrowing::PathElem::Key(root, narrowing::KeyKind::Property) => {
                let Type::StringLiteral(name) = self.constant_root_type(root)?.peel().clone()
                else {
                    return None;
                };
                name
            }
            _ => return None,
        };
        let Type::Object { fields, .. } = receiver_ty.peel() else {
            return None;
        };
        fields
            .contains_key(&name)
            .then_some(narrowing::PathElem::Field(name))
    }

    pub(super) fn type_has_getter(&self, ty: &Type, field: &str) -> bool {
        match ty.peel() {
            Type::ClassRef { mangled, args, .. } => {
                self.class_getter(mangled, args, field).is_some()
            }
            Type::Union(members) => members
                .iter()
                .any(|member| self.type_has_getter(member, field)),
            _ => false,
        }
    }

    fn receiver_type_has_getter(
        &self,
        receiver: &TypedExpr,
        field: &str,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        if self.type_has_getter(&receiver.ty, field) {
            return Ok(true);
        }
        Ok(match &receiver.kind {
            crate::TypedExprKind::NonNullAssert { value }
            | crate::TypedExprKind::Cast { value, .. } => self.receiver_type_has_getter(
                self.typed_ast
                    .try_expr(*value)
                    .map_err(crate::typechecker::arena_failure)?,
                field,
            )?,
            _ => false,
        })
    }

    /// True/false narrowing envs for a condition, with any view whose source
    /// cannot be safely re-emitted dropped.
    ///
    /// A view survives if its source is still emittable (names no narrow shadow,
    /// or one that is still live) or the wrap site could rebuild it from
    /// declared types. The `or` matters in both directions: index paths have no
    /// synthesizable form — `synthesize_*_source` bails on `PathElem::Index` —
    /// and survive only on the first test; a path whose shadow has been popped
    /// survives only on the second.
    ///
    /// Dropping here rather than at wrap time is deliberate: by wrap time the
    /// branch body has already been inferred and every in-region read rewritten
    /// to a `LocalNarrowRef`, so removing the region would leave those reads
    /// with nothing to bind to. Refusing up front costs a missed narrowing (an
    /// ordinary "possibly null" error, with a hint) instead of a compiler panic.
    pub(super) fn predicate_envs(
        &mut self,
        cond_expr_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let (mut true_env, mut false_env) = self.predicate_envs_unfiltered(cond_expr_id)?;
        self.retain_emittable_views(&mut true_env)?;
        self.retain_emittable_views(&mut false_env)?;
        Ok((true_env, false_env))
    }

    /// Whether `cond` can be true. A comparison cannot when it narrows a path
    /// to nothing, as `s !== null` does where `s` can only be `null`; `&&`,
    /// `||` and `!` combine their operands' answers. Anything else can.
    pub(super) fn condition_can_hold(
        &mut self,
        cond_expr_id: ExprId,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        self.condition_can_be(cond_expr_id, true)
    }

    pub(super) fn condition_can_be(
        &mut self,
        cond_expr_id: ExprId,
        outcome: bool,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        use crate::{BinOp, TypedExprKind, UnOp};
        Ok(
            match self
                .typed_ast
                .try_expr(cond_expr_id)
                .map_err(crate::typechecker::arena_failure)?
                .kind
                .clone()
            {
                TypedExprKind::Binary {
                    op: op @ (BinOp::And | BinOp::Or),
                    lhs,
                    rhs,
                } => {
                    // `a && b` is true only if both are, and false if either is.
                    let needs_both = (op == BinOp::And) == outcome;
                    let lhs_can = self.condition_can_be(lhs, outcome)?;
                    let rhs_can = self.condition_can_be(rhs, outcome)?;
                    if needs_both {
                        lhs_can && rhs_can
                    } else {
                        lhs_can || rhs_can
                    }
                }
                TypedExprKind::Unary {
                    op: UnOp::Not,
                    operand,
                } => self.condition_can_be(operand, !outcome)?,
                TypedExprKind::Narrowed { inner, .. } => self.condition_can_be(inner, outcome)?,
                // A type guard proves its predicate only when it returns true.
                TypedExprKind::Call { .. }
                | TypedExprKind::CallClosure { .. }
                | TypedExprKind::GenericCall { .. }
                | TypedExprKind::MethodCall { .. }
                | TypedExprKind::GenericMethodCall { .. }
                    if !outcome =>
                {
                    true
                }
                _ => {
                    // Unfiltered: dropping unemittable views could drop the empty one.
                    let (true_env, false_env) = self.predicate_envs_unfiltered(cond_expr_id)?;
                    let env = if outcome { true_env } else { false_env };
                    !is_unreachable_env(&env)
                }
            },
        )
    }

    fn retain_emittable_views(
        &mut self,
        env: &mut narrowing::NarrowEnv,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let candidates: Vec<(narrowing::ReferencePath, ExprId)> =
            env.iter().map(|(p, v)| (p.clone(), v.source)).collect();
        let mut doomed: Vec<narrowing::ReferencePath> = Vec::new();
        for (path, source) in candidates {
            if self.source_shadow_is_live(source)? {
                continue;
            }
            // Ask the real wrap-time synthesizer rather than a second copy of
            // its rules: it runs against this same env, so its answer here is
            // the answer the wrap site will give. The throwaway nodes it
            // allocates are unreachable and never emitted.
            let span = self
                .typed_ast
                .try_expr(source)
                .map_err(crate::typechecker::arena_failure)?
                .span;
            if self
                .synthesize_wrap_time_source(&*env, &path, span)?
                .is_some()
            {
                continue;
            }
            doomed.push(path);
        }
        for path in doomed {
            if let Some(view) = env.remove(&path) {
                env.dropped.insert(path, view.narrowed_ty);
            }
        }
        Ok(())
    }

    pub(super) fn predicate_envs_unfiltered(
        &mut self,
        cond_expr_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let (mut true_env, mut false_env) = self.direct_predicate_envs(cond_expr_id)?;
        if let Some((alias_true, alias_false)) = self.aliased_condition_envs(cond_expr_id)? {
            add_missing_views(&mut true_env, alias_true);
            add_missing_views(&mut false_env, alias_false);
        }
        Ok((true_env, false_env))
    }

    /// What `cond_expr_id` narrows by its own form, before any `const` it
    /// reads is seen through.
    fn direct_predicate_envs(
        &mut self,
        cond_expr_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        use crate::{BinOp, TypedExprKind, UnOp};
        // Take an owned copy of the condition's kind / span / ty so we
        // can drop the immutable borrow on `self.typed_ast` before
        // calling helpers that mutate `self`.
        let cond = self
            .typed_ast
            .try_expr(cond_expr_id)
            .map_err(crate::typechecker::arena_failure)?;
        let cond_kind = cond.kind.clone();
        Ok(match cond_kind {
            TypedExprKind::Binary { op, lhs, rhs } if matches!(op, BinOp::Eq | BinOp::NotEq) => {
                let (mut true_env, mut false_env) = self
                    .try_predicate_envs_literal_equality(op, lhs, rhs)?
                    .map(Ok)
                    .unwrap_or_else(|| self.predicate_envs_eq_nullish(op, lhs, rhs))?;
                // A constant on the left leaves the right as the tested path,
                // read after anything it writes. A constant on the right writes
                // nothing after the left is read; skipping the scan also keeps a
                // switch's synthesized `discriminant === case` comparisons, whose
                // case value is allocated after every earlier case body, from
                // rescanning those bodies for each case.
                if !self.is_constant_operand(lhs)? && !self.is_constant_operand(rhs)? {
                    self.forget_later_writes(&mut true_env, lhs, rhs)?;
                    self.forget_later_writes(&mut false_env, lhs, rhs)?;
                }
                (true_env, false_env)
            }
            TypedExprKind::Binary {
                op: BinOp::And,
                lhs,
                rhs,
            } => self.predicate_envs_and(lhs, rhs)?,
            TypedExprKind::Binary {
                op: BinOp::Or,
                lhs,
                rhs,
            } => self.predicate_envs_or(lhs, rhs)?,
            TypedExprKind::Binary {
                op: BinOp::In,
                lhs,
                rhs,
            } => self.predicate_envs_in_operator(lhs, rhs)?,
            TypedExprKind::InstanceOf { value, class } => {
                // An always-false / non-class test resolves `class` to `Type::Error` in
                // inference; don't narrow.
                if matches!(class.peel(), crate::types::Type::Error) {
                    (narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new())
                } else {
                    self.narrow_path_to_asserted(value, &class)?
                        .unwrap_or_else(|| {
                            (narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new())
                        })
                }
            }
            TypedExprKind::TypeofTag { value, tag } => {
                let facts = match tag {
                    crate::TypeofTagKind::Undefined => narrowing::TypeFacts::IS_UNDEFINED,
                    crate::TypeofTagKind::BigInt => narrowing::TypeFacts::IS_BIGINT,
                    crate::TypeofTagKind::Number => narrowing::TypeFacts::IS_NUMBER,
                    crate::TypeofTagKind::String => narrowing::TypeFacts::IS_STRING,
                    crate::TypeofTagKind::Boolean => narrowing::TypeFacts::IS_BOOLEAN,
                    crate::TypeofTagKind::Object => narrowing::TypeFacts::IS_OBJECT,
                    crate::TypeofTagKind::Function => narrowing::TypeFacts::IS_FUNCTION,
                };
                self.predicate_envs_typeof_tag(value, facts)?
            }
            TypedExprKind::Unary {
                op: UnOp::Not,
                operand,
            } => {
                let (t, f) = self.predicate_envs_unfiltered(operand)?;
                (f, t)
            }
            TypedExprKind::Narrowed { inner, .. } => {
                // See through `Narrowed` wrappers that `wrap_narrow_exprs` installs on `&&`/`||` RHS.
                self.predicate_envs_unfiltered(inner)?
            }
            TypedExprKind::Call { .. }
            | TypedExprKind::CallClosure { .. }
            | TypedExprKind::GenericCall { .. }
            | TypedExprKind::MethodCall {
                type_predicate: Some(_),
                ..
            }
            | TypedExprKind::GenericMethodCall { .. } => {
                match self.called_predicate(cond_expr_id)? {
                    Some((predicate, args)) => self.guard_envs(&predicate, &args, cond_expr_id)?,
                    None => (narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()),
                }
            }
            TypedExprKind::MethodCall {
                receiver,
                iface,
                member,
                args,
                type_predicate: None,
                private_name: _,
            } if member.is_named("every") && iface == crate::mangle::prelude("Array") => {
                self.every_guard_envs(receiver, &args, cond_expr_id)?
            }
            TypedExprKind::LocalRef { .. }
            | TypedExprKind::LocalNarrowRef { .. }
            | TypedExprKind::GlobalRef { .. }
            | TypedExprKind::FieldAccess { .. }
            | TypedExprKind::IndexAccess { .. }
            | TypedExprKind::Cast { .. }
            | TypedExprKind::NonNullAssert { .. }
            | TypedExprKind::Sequence { .. } => self.predicate_envs_truthiness(cond_expr_id)?,
            TypedExprKind::OptionalChain { .. } => (
                self.optional_chain_nonnull_env(cond_expr_id)?,
                narrowing::NarrowEnv::new(),
            ),
            _ => (narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()),
        })
    }

    /// The predicate a call's callee declares, with the call's arguments.
    /// `asserted_type` is already substituted with a generic call's bindings.
    fn called_predicate(
        &self,
        call: ExprId,
    ) -> Result<Option<(crate::TypePredicate, Vec<ExprId>)>, crate::compiler_error::CompilerFailure>
    {
        use crate::TypedExprKind;
        let kind = &self
            .typed_ast
            .try_expr(call)
            .map_err(crate::typechecker::arena_failure)?
            .kind;
        Ok(match kind {
            TypedExprKind::Call {
                args,
                type_predicate: Some(predicate),
                ..
            }
            | TypedExprKind::MethodCall {
                args,
                type_predicate: Some(predicate),
                ..
            } => Some(((**predicate).clone(), args.clone())),
            TypedExprKind::GenericCall {
                args,
                type_predicate: Some(predicate),
                ..
            }
            | TypedExprKind::GenericMethodCall {
                args,
                type_predicate: Some(predicate),
                ..
            } => Some(((**predicate).clone(), args.iter().map(|a| a.expr).collect())),
            TypedExprKind::CallClosure { callee, args, .. } => {
                match self
                    .typed_ast
                    .try_expr(*callee)
                    .map_err(crate::typechecker::arena_failure)?
                    .ty
                    .peel()
                {
                    Type::Function {
                        predicate: Some(predicate),
                        ..
                    } => Some(((**predicate).clone(), args.clone())),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    /// After a statement that calls an assertion function,
    /// `assertIsString(v);`, the argument is narrowed for the statements that
    /// follow: a call that returns proves the assertion. The narrowing is
    /// installed the way `if (typeof v !== "string") throw …;` installs its
    /// false side. As in tsc, a call target that is not declared with an
    /// explicit type is an error (TS2775, TS2776) and narrows nothing.
    pub(super) fn narrow_after_assertion(
        &mut self,
        call: ExprId,
        span: crate::Span,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let Some((predicate, args)) = self.called_predicate(call)? else {
            return Ok(());
        };
        if predicate.kind.is_guard() {
            return Ok(());
        }
        match self.assertion_target(call)? {
            AssertionTarget::Declared => {}
            AssertionTarget::Inferred => {
                self.error(
                    span,
                    "assertions require every name in the call target to be declared with an explicit type annotation".to_string(),
                );
                return Ok(());
            }
            AssertionTarget::NotAName => {
                self.error(
                    span,
                    "assertions require the call target to be an identifier or qualified name"
                        .to_string(),
                );
                return Ok(());
            }
        }
        if !predicate.subject.is_parameter() {
            return Ok(());
        }
        let Some(&arg) = args.get(predicate.parameter_index as usize) else {
            return Ok(());
        };
        if !self.reachable {
            return Ok(());
        }
        // `asserts x is T` narrows `x` to `T`; `asserts x` narrows as the
        // argument does when it is a condition, so `check(v !== null)` works.
        let mut env = if predicate.kind == crate::PredicateKind::AssertsTruthy {
            self.predicate_envs_unfiltered(arg)?.0
        } else {
            match self.predicate_envs_user_guard(&predicate, &args)? {
                Some((true_env, _)) => true_env,
                None => return Ok(()),
            }
        };
        self.forget_later_writes(&mut env, arg, call)?;
        self.retain_emittable_views(&mut env)?;
        self.push_narrow_frame(env);
        let narrowings = self.snapshot_active_narrowings(0).0;
        self.pop_narrow_frame()?;
        self.install_joined_narrowings(narrowings, span)
    }

    /// How an assertion call names its target, which tsc checks before it
    /// narrows: every name in it must be declared with an explicit type.
    fn assertion_target(
        &self,
        call: ExprId,
    ) -> Result<AssertionTarget, crate::compiler_error::CompilerFailure> {
        let TypedExprKind::CallClosure { callee, .. } = &self
            .typed_ast
            .try_expr(call)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            // A function or method, called directly.
            return Ok(AssertionTarget::Declared);
        };
        self.name_target(*callee)
    }

    /// A function, an import, a nested function declaration, or a variable
    /// or parameter with a type annotation such as `typeof assertIsString` is
    /// declared, and so is a member read off one or off `this`. A value whose
    /// assertion was only inferred, `const check = (x: unknown): asserts x => …`,
    /// is not.
    fn name_target(
        &self,
        name: ExprId,
    ) -> Result<AssertionTarget, crate::compiler_error::CompilerFailure> {
        Ok(
            match &self
                .typed_ast
                .try_expr(name)
                .map_err(crate::typechecker::arena_failure)?
                .kind
            {
                TypedExprKind::FunctionRef { .. } | TypedExprKind::This => {
                    AssertionTarget::Declared
                }
                TypedExprKind::LocalRef { ident, .. } => {
                    let nested_function = self
                        .scopes
                        .get(&ident.name)
                        .is_some_and(|entry| entry.nested_function.is_some());
                    if nested_function || self.is_local_annotated(&ident.name) {
                        AssertionTarget::Declared
                    } else {
                        AssertionTarget::Inferred
                    }
                }
                // A narrowed callee's type is not its declared type, so tsc
                // reports it too.
                TypedExprKind::LocalNarrowRef { .. } => AssertionTarget::Inferred,
                TypedExprKind::GlobalRef { mangled, .. } if self.is_global_inferred(mangled) => {
                    AssertionTarget::Inferred
                }
                TypedExprKind::GlobalRef { .. } => AssertionTarget::Declared,
                TypedExprKind::FieldAccess { receiver, .. }
                | TypedExprKind::InterfacePropertyAccess { receiver, .. } => {
                    self.name_target(*receiver)?
                }
                _ => AssertionTarget::NotAName,
            },
        )
    }

    /// A user-defined guard's narrowing of its argument, without what a later
    /// argument writes. An assertion narrows nothing here: its call returns
    /// `void`, which no condition accepts.
    fn guard_envs(
        &mut self,
        predicate: &crate::TypePredicate,
        args: &[ExprId],
        call: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        if predicate.kind.is_assertion() {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        }
        let Some((mut true_env, mut false_env)) =
            self.predicate_envs_user_guard(predicate, args)?
        else {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        };
        if predicate.subject.is_parameter()
            && let Some(&arg) = args.get(predicate.parameter_index as usize)
        {
            self.forget_later_writes(&mut true_env, arg, call)?;
            self.forget_later_writes(&mut false_env, arg, call)?;
        }
        Ok((true_env, false_env))
    }

    /// `xs.every(guard)` with a guard `(x) => x is S` narrows `xs` to `S[]`, or
    /// `readonly S[]` for a readonly `xs`, as tsc's `this is S[]` overloads do.
    fn every_guard_envs(
        &mut self,
        receiver: ExprId,
        args: &[ExprId],
        call: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let empty = || (narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new());
        let Some(&callback) = args.first() else {
            return Ok(empty());
        };
        let Type::Function {
            predicate: Some(predicate),
            ..
        } = self
            .typed_ast
            .try_expr(callback)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .peel()
            .clone()
        else {
            return Ok(empty());
        };
        // An assertion or `this` predicate is not a parameter guard: tsc picks
        // the plain overload for it.
        if !predicate.kind.is_guard()
            || !predicate.subject.is_parameter()
            || predicate.parameter_index != 0
        {
            return Ok(empty());
        }
        let asserted = Type::Array(Box::new(predicate.asserted_type));
        let receiver_ty = &self
            .typed_ast
            .try_expr(receiver)
            .map_err(crate::typechecker::arena_failure)?
            .ty;
        // tsc's `ReadonlyArray#every` asserts `this is readonly S[]`.
        let asserted = if receiver_ty.is_readonly_array() {
            Type::Readonly(Box::new(asserted))
        } else {
            asserted
        };
        let Some((mut true_env, mut false_env)) =
            self.narrow_path_to_asserted(receiver, &asserted)?
        else {
            return Ok(empty());
        };
        self.forget_later_writes(&mut true_env, receiver, call)?;
        self.forget_later_writes(&mut false_env, receiver, call)?;
        Ok((true_env, false_env))
    }

    /// A literal, `null` or `undefined`: an operand that reads no reference path.
    fn is_constant_operand(
        &self,
        id: ExprId,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        Ok(matches!(
            self.typed_ast
                .try_expr(id)
                .map_err(crate::typechecker::arena_failure)?
                .kind,
            crate::TypedExprKind::Null | crate::TypedExprKind::Undefined
        ) || comparison_literal(&self.typed_ast, id)?.is_some())
    }

    fn predicate_envs_and(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let (mut lhs_true, lhs_false) = self.predicate_envs_unfiltered(lhs)?;
        // The right side runs only when the left is true.
        self.forget_later_writes(&mut lhs_true, lhs, rhs)?;
        self.push_narrow_frame(lhs_true.clone());
        let (rhs_true, rhs_false) = self.predicate_envs_unfiltered(rhs)?;
        self.pop_narrow_frame()?;
        let mut rhs_failure = lhs_true.clone();
        rhs_failure.extend(rhs_false);
        let false_env = join_condition_envs(lhs_false, rhs_failure);
        // RHS supersedes LHS — ran under LHS narrowing, so its view is at least as specific.
        let mut composed = lhs_true;
        for (path, view) in rhs_true.into_iter() {
            composed.insert(path, view);
        }
        Ok((composed, false_env))
    }

    fn predicate_envs_or(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let (lhs_true, mut lhs_false) = self.predicate_envs_unfiltered(lhs)?;
        // The right side runs only when the left is false.
        self.forget_later_writes(&mut lhs_false, lhs, rhs)?;
        self.push_narrow_frame(lhs_false.clone());
        let (rhs_true, rhs_false) = self.predicate_envs_unfiltered(rhs)?;
        self.pop_narrow_frame()?;
        let mut rhs_success = lhs_false.clone();
        rhs_success.extend(rhs_true);
        let true_env = join_condition_envs(lhs_true, rhs_success);
        let mut composed = lhs_false;
        for (path, view) in rhs_false.into_iter() {
            composed.insert(path, view);
        }
        Ok((true_env, composed))
    }

    /// The narrowing where `operand` is `null` or `undefined`: the right side
    /// of `operand ?? …`. An operand that can hold only one of them narrows as
    /// a comparison with it does; one that can hold both, as the join of the
    /// two.
    pub(super) fn nullish_operand_env(
        &mut self,
        operand: ExprId,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        let operand_ty = self
            .typed_ast
            .try_expr(operand)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        let can_be = |nullish: &Type| super::assignable(nullish, &operand_ty, self.resolver());
        Ok(match (can_be(&Type::Null), can_be(&Type::Undefined)) {
            (true, false) => self.equal_to_nullish_env(operand, Type::Null)?,
            (false, true) => self.equal_to_nullish_env(operand, Type::Undefined)?,
            _ => {
                let null_env = self.equal_to_nullish_env(operand, Type::Null)?;
                let undefined_env = self.equal_to_nullish_env(operand, Type::Undefined)?;
                join_condition_envs(null_env, undefined_env)
            }
        })
    }

    /// The narrowing where `operand === nullish`, for `nullish` `null` or
    /// `undefined`.
    fn equal_to_nullish_env(
        &mut self,
        operand: ExprId,
        nullish: Type,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        let span = self
            .typed_ast
            .try_expr(operand)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        let kind = if matches!(nullish, Type::Undefined) {
            crate::TypedExprKind::Undefined
        } else {
            crate::TypedExprKind::Null
        };
        let literal = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span,
                ty: nullish,
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok(self
            .predicate_envs_eq_nullish(crate::BinOp::Eq, operand, literal)?
            .0)
    }

    fn predicate_envs_eq_nullish(
        &mut self,
        op: crate::BinOp,
        lhs_id: ExprId,
        rhs_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        use crate::{BinOp, TypedExprKind};
        let lhs = self
            .typed_ast
            .try_expr(lhs_id)
            .map_err(crate::typechecker::arena_failure)?;
        let rhs = self
            .typed_ast
            .try_expr(rhs_id)
            .map_err(crate::typechecker::arena_failure)?;
        // Prefer the literal as the compared value when the tested path is
        // itself already narrowed to a nullish singleton. Loop rechecking and
        // branch joins still need facts for that path.
        let (chain_id, compared_ty) = if matches!(rhs.ty.peel(), Type::Null | Type::Undefined)
            && !matches!(lhs.kind, TypedExprKind::Null | TypedExprKind::Undefined)
        {
            (lhs_id, rhs.ty.peel().clone())
        } else if matches!(lhs.ty.peel(), Type::Null | Type::Undefined) {
            (rhs_id, lhs.ty.peel().clone())
        } else {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        };
        let compares_undefined = matches!(compared_ty, Type::Undefined);
        let (eq_fact, neq_fact) = if compares_undefined {
            (
                narrowing::TypeFacts::EQ_UNDEFINED,
                narrowing::TypeFacts::NE_UNDEFINED,
            )
        } else {
            (narrowing::TypeFacts::EQ_NULL, narrowing::TypeFacts::NE_NULL)
        };
        if matches!(
            self.typed_ast
                .try_expr(chain_id)
                .map_err(crate::typechecker::arena_failure)?
                .kind,
            TypedExprKind::OptionalChain { .. }
        ) {
            if let Some(envs) =
                self.narrow_optional_chain_discriminant(op, chain_id, &compared_ty)?
            {
                return Ok(envs);
            }
            // A chain that differs from null can still have short-circuited to
            // undefined. Only excluding undefined proves receiver presence.
            if !compares_undefined {
                let equals_null = self.optional_chain_present_env(chain_id, eq_fact)?;
                return Ok(if op == BinOp::Eq {
                    (equals_null, narrowing::NarrowEnv::new())
                } else {
                    (narrowing::NarrowEnv::new(), equals_null)
                });
            }
            let nonnull = self.optional_chain_present_env(chain_id, neq_fact)?;
            return Ok(if op == BinOp::Eq {
                (narrowing::NarrowEnv::new(), nonnull)
            } else {
                (nonnull, narrowing::NarrowEnv::new())
            });
        }
        let path_expr = self
            .typed_ast
            .try_expr(chain_id)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(path) = self.expr_to_reference_path(path_expr)? else {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        };
        let exclusions = self.known_exclusions(&path);
        if self.path_root_is_captured_mutator(&path) {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        }
        let path_ty = self.narrowing_source_ty_at(chain_id, path_expr)?;
        // Never introduce a null alternative that the operand cannot hold.
        // Keep the non-null fact even when already proven: loop rechecking
        // needs it after invalidating the enclosing guard at a back edge.
        let can_be_compared = super::assignable(&compared_ty, &path_ty, self.resolver());
        let path_span = path_expr.span;
        let fallback_kind = path_expr.kind.clone();
        let (mut eq_env, mut neq_env) =
            self.nullish_discriminant_envs(&path, &fallback_kind, path_span, &compared_ty)?;

        // Prefer un-narrowed source so NarrowRegion materialization avoids dangling chain shadows.
        let source_kind = self
            .synthesize_unnarrowed_source(&path, path_span)?
            .unwrap_or(fallback_kind);
        let source_eq = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind.clone(),
                span: path_span,
                ty: path_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source_neq = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind,
                span: path_span,
                ty: path_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        // A local whose type can't hold the compared value is `never` where it
        // equals it. A type parameter can hold anything, so it narrows nothing.
        let never_equal = !can_be_compared
            && self.rules_out_to_never(&path)
            && !narrowing::has_erased_member(&path_ty);
        if can_be_compared || never_equal {
            eq_env.insert(
                path.clone(),
                narrowing::NarrowedView {
                    evolving: None,
                    narrowed_ty: if can_be_compared {
                        with_type_parameters_of(&path_ty, compared_ty.clone())
                    } else {
                        narrowing::RULED_OUT
                    },
                    facts: eq_fact,
                    excluded_literals: exclusions.clone(),
                    binding: self.mint_narrow_binding(path_span)?,
                    source: source_eq,
                },
            );
        }
        // A field narrowed to only the compared value reads its declared type,
        // less that value, once proven otherwise: a call or an alias may have
        // written it since, and codegen would trust a `never`. Only a field
        // that can't hold anything else is `never`.
        let strip_compared = |ty: &Type| {
            if compares_undefined {
                narrowing::strip_undefined(ty)
            } else {
                narrowing::strip_null(ty)
            }
        };
        let stripped = strip_compared(&path_ty);
        let unequal_ty = if narrowing::is_ruled_out(&stripped) && !self.rules_out_to_never(&path) {
            self.declared_path_ty(&path)
                .map(|declared| strip_compared(&declared))
                .filter(|declared| !narrowing::is_ruled_out(declared))
                .unwrap_or(Type::Never)
        } else {
            stripped
        };
        neq_env.insert(
            path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: unequal_ty,
                facts: neq_fact,
                excluded_literals: exclusions.clone(),
                binding: self.mint_narrow_binding(path_span)?,
                source: source_neq,
            },
        );

        Ok(match op {
            BinOp::Eq => (eq_env, neq_env),
            BinOp::NotEq => (neq_env, eq_env),
            _ => {
                return Err(super::inference_failure(
                    "non-equality operator reached predicate narrowing",
                ));
            }
        })
    }

    /// The views `s.kind === null` (or `=== undefined`, for `compared_ty`)
    /// puts on `s` when `kind` is a discriminant some member types with that
    /// value: as for a literal, the members whose `kind` may be it where it is,
    /// and the rest where it isn't. Empty otherwise.
    fn nullish_discriminant_envs(
        &mut self,
        path: &narrowing::ReferencePath,
        path_kind: &crate::TypedExprKind,
        path_span: Span,
        compared_ty: &Type,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let none = (narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new());
        if path.chain.is_empty() {
            return Ok(none);
        }
        let Some(root) = self.discriminant_root(path, path_kind, path_span)? else {
            return Ok(none);
        };
        let Type::Union(members) = root.ty.peel() else {
            return Ok(none);
        };
        let Some(key_tys) = (match &root.key {
            DiscriminantKey::Field(key) => self.discriminant_field_types(members, key),
            DiscriminantKey::Position(position) => discriminant_element_types(members, *position),
        }) else {
            return Ok(none);
        };
        let split = self.split_by_key_types(members, key_tys, compared_ty);
        let root_kind = self.discriminant_root_source(&root)?;
        self.root_discriminant_envs(
            crate::BinOp::Eq,
            root.path,
            root.ty,
            root.span,
            root_kind,
            split,
        )
    }

    /// A truthy chain result proves every optional receiver was present.
    /// A falsy result may have short-circuited and contributes no false facts.
    fn optional_chain_nonnull_env(
        &mut self,
        chain_id: ExprId,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        self.optional_chain_present_env(chain_id, narrowing::TypeFacts::TRUTHY)
    }

    fn optional_chain_present_env(
        &mut self,
        chain_id: ExprId,
        result_facts: narrowing::TypeFacts,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        self.optional_chain_reached_env(chain_id, result_facts, |_, _| Ok(None))
    }

    /// A chain's views read its receivers as the chain does, so a write a
    /// later step makes (`o?.f(o = undefined)`) drops what it replaced.
    fn forget_writes_in_chain(
        &self,
        env: &mut narrowing::NarrowEnv,
        chain_id: ExprId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let crate::TypedExprKind::OptionalChain { base, .. } = self
            .typed_ast
            .try_expr(chain_id)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            return Ok(());
        };
        self.forget_later_writes(env, base, chain_id)
    }

    /// `env` with the chain's `result` read narrowed to `result_facts`.
    fn with_chain_result_present(
        &mut self,
        mut env: narrowing::NarrowEnv,
        result: ExprId,
        null: ExprId,
        result_facts: narrowing::TypeFacts,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        let result_path = {
            let result_expr = self
                .typed_ast
                .try_expr(result)
                .map_err(crate::typechecker::arena_failure)?;
            self.expr_to_reference_path(result_expr)?
        };
        let mut result_env = self
            .predicate_envs_eq_nullish(crate::BinOp::NotEq, result, null)?
            .0;
        // A discriminant view on the result's object holds where the result
        // isn't `null`, which only a truthy result proves.
        if result_facts != narrowing::TypeFacts::TRUTHY {
            result_env.retain(|path, _| Some(path) == result_path.as_ref());
        }
        if let Some(view) = result_path
            .as_ref()
            .and_then(|path| result_env.get_mut(path))
        {
            let source_ty = self
                .typed_ast
                .try_expr(view.source)
                .map_err(crate::typechecker::arena_failure)?
                .ty
                .clone();
            let resolver = self.resolver();
            view.narrowed_ty =
                narrowing::intersect_with_types(&source_ty, result_facts, Some(resolver));
            view.facts = result_facts;
        }
        env.extend(result_env);
        Ok(env)
    }

    /// Where a test on an optional chain's result passes only for a value the
    /// chain produced, as TypeScript narrows `o?.foo === value`: every optional
    /// receiver is present, and the chain's result, read as `o.foo`, has
    /// `result_facts`, or narrows as `narrow_result` narrows it where that
    /// narrows it at all. Empty when the chain isn't one we follow.
    fn optional_chain_reached_env(
        &mut self,
        chain_id: ExprId,
        result_facts: narrowing::TypeFacts,
        narrow_result: impl FnOnce(
            &mut Self,
            ExprId,
        ) -> Result<
            Option<narrowing::NarrowEnv>,
            crate::compiler_error::CompilerFailure,
        >,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        let Some(ChainReceivers {
            mut env,
            result,
            null,
        }) = self.optional_chain_receivers_env(chain_id)?
        else {
            return Ok(narrowing::NarrowEnv::new());
        };
        let Some(result) = result else {
            self.forget_writes_in_chain(&mut env, chain_id)?;
            return Ok(env);
        };
        // The result is read where every receiver is present, so a test on
        // `o?.n.kind` narrows `o.n` as one on `o.n.kind` would.
        self.push_narrow_frame(env.clone());
        let result_env = narrow_result(self, result);
        self.pop_narrow_frame()?;
        let mut env = match result_env? {
            // The test's own narrowing of the result is finer than presence.
            Some(result_env) => {
                env.extend_env(result_env);
                env
            }
            None => self.with_chain_result_present(env, result, null, result_facts)?,
        };
        self.forget_writes_in_chain(&mut env, chain_id)?;
        Ok(env)
    }

    /// `o?.foo instanceof C`, or a guard asserting a type without `undefined`,
    /// holds only where the chain ran to its end.
    pub(super) fn narrow_optional_chain_to_asserted(
        &mut self,
        chain_id: ExprId,
        asserted: &Type,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        if super::expr::type_admits_undefined(asserted, self.resolver()) {
            return Ok(None);
        }
        let reached = self.optional_chain_reached_env(
            chain_id,
            narrowing::TypeFacts::NE_UNDEFINED,
            |this, result| {
                Ok(this
                    .narrow_path_to_asserted(result, asserted)?
                    .map(|(asserted, _)| asserted))
            },
        )?;
        Ok(Some((reached, narrowing::NarrowEnv::new())))
    }

    /// The [`ChainReceivers`] of a chain. The result is a reference when every
    /// step is a property or element read of a field.
    fn optional_chain_receivers_env(
        &mut self,
        chain_id: ExprId,
    ) -> Result<Option<ChainReceivers>, crate::compiler_error::CompilerFailure> {
        use crate::{TypedChainPart, TypedExprKind};
        let chain = self
            .typed_ast
            .try_expr(chain_id)
            .map_err(crate::typechecker::arena_failure)?
            .clone();
        let TypedExprKind::OptionalChain { base, parts } = chain.kind else {
            return Ok(None);
        };
        let mut env = narrowing::NarrowEnv::new();
        let null = self.null_literal_at(chain_id)?;
        let mut receiver = base;
        let mut parts = parts.into_iter().peekable();
        while let Some(part) = parts.next() {
            if part.is_optional() {
                env.extend(self.receiver_present_env(receiver, null)?);
            }
            let receiver_expr = self
                .typed_ast
                .try_expr(receiver)
                .map_err(crate::typechecker::arena_failure)?;
            let (span, mut ty) = (part.span(), part.result_ty().clone());
            // A constraint view of a receiver that may be missing keeps room
            // for `undefined` (see `infer_chain_steps`). The `?.` after it
            // proves the receiver present, so the view it narrows is the
            // bound's alone.
            if matches!(part, TypedChainPart::Constraint { .. })
                && parts.peek().is_some_and(TypedChainPart::is_optional)
            {
                ty = narrowing::strip_undefined(&ty);
            }
            let is_index = matches!(part, TypedChainPart::Index { .. });
            let kind = match part {
                TypedChainPart::Field { name, .. } => {
                    // A getter's value, like a call's, may change between
                    // reads. A primitive's property (`s?.length`) is no field
                    // path: a view on it would read `s` as an object.
                    if self.receiver_type_has_getter(receiver_expr, &name.name)?
                        || !reads_fields(&receiver_expr.ty)
                    {
                        return Ok(Some(ChainReceivers {
                            env,
                            result: None,
                            null,
                        }));
                    }
                    TypedExprKind::FieldAccess {
                        receiver,
                        name,
                        private_name: None,
                    }
                }
                TypedChainPart::Index { idx, .. } => {
                    if !reads_fields(&receiver_expr.ty) {
                        return Ok(Some(ChainReceivers {
                            env,
                            result: None,
                            null,
                        }));
                    }
                    TypedExprKind::IndexAccess {
                        receiver,
                        index: idx,
                    }
                }
                // A call's result is no reference, nor is a property an
                // interface implements (`m?.size`), so nothing after it narrows.
                TypedChainPart::InterfaceProperty { .. }
                | TypedChainPart::Call { .. }
                | TypedChainPart::MethodCall { .. }
                | TypedChainPart::NonNull { .. } => {
                    return Ok(Some(ChainReceivers {
                        env,
                        result: None,
                        null,
                    }));
                }
                TypedChainPart::Constraint { .. } => TypedExprKind::Cast {
                    value: receiver,
                    target_ty: ty.clone(),
                    check: None,
                },
            };
            let previous_receiver = receiver;
            receiver = self
                .typed_ast
                .try_push_expr(TypedExpr { kind, span, ty })
                .map_err(crate::typechecker::arena_failure)?;
            let read = self
                .typed_ast
                .try_expr(receiver)
                .map_err(crate::typechecker::arena_failure)?;
            // A read with no reference form, or an element read by a constant
            // key that names a getter, may not repeat its value.
            let unstable_read = match self.expr_to_reference_path(read)? {
                None => true,
                Some(_) if !is_index => false,
                Some(path) => match path.chain.last() {
                    Some(narrowing::PathElem::Field(name)) => {
                        let previous = self
                            .typed_ast
                            .try_expr(previous_receiver)
                            .map_err(crate::typechecker::arena_failure)?;
                        self.receiver_type_has_getter(previous, name)?
                    }
                    _ => false,
                },
            };
            if unstable_read {
                return Ok(Some(ChainReceivers {
                    env,
                    result: None,
                    null,
                }));
            }
        }
        Ok(Some(ChainReceivers {
            env,
            result: Some(receiver),
            null,
        }))
    }

    /// `receiver` narrowed to neither `null` nor `undefined`.
    fn receiver_present_env(
        &mut self,
        receiver: ExprId,
        null: ExprId,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        let mut env = self
            .predicate_envs_eq_nullish(crate::BinOp::NotEq, receiver, null)?
            .0;
        for view in env.values_mut() {
            view.narrowed_ty = narrowing::strip_nullish(&view.narrowed_ty);
            view.facts |= narrowing::TypeFacts::NE_UNDEFINED;
        }
        Ok(env)
    }

    fn null_literal_at(
        &mut self,
        at: ExprId,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let span = self
            .typed_ast
            .try_expr(at)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        self.typed_ast
            .try_push_expr(TypedExpr {
                kind: crate::TypedExprKind::Null,
                span,
                ty: Type::Null,
            })
            .map_err(crate::typechecker::arena_failure)
    }

    fn predicate_envs_in_operator(
        &mut self,
        lhs_id: ExprId,
        rhs_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        use crate::TypedExprKind;
        let lhs = self
            .typed_ast
            .try_expr(lhs_id)
            .map_err(crate::typechecker::arena_failure)?;
        let field_name = match (&lhs.kind, lhs.ty.peel()) {
            (TypedExprKind::String(s), _) | (_, Type::StringLiteral(s)) => s.clone(),
            _ => return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new())),
        };
        let rhs = self
            .typed_ast
            .try_expr(rhs_id)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(path) = self.expr_to_reference_path(rhs)? else {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        };
        if self.path_root_is_captured_mutator(&path) {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        }
        let path_ty = self.narrowing_source_ty_at(rhs_id, rhs)?;
        let path_span = rhs.span;
        let fallback_kind = rhs.kind.clone();

        let (true_ty, false_ty) =
            narrowing::narrow_field_presence(&path_ty, &field_name, &|member, field| {
                self.presence_member_field(member, field)
            });

        let source_kind = self
            .synthesize_unnarrowed_source(&path, path_span)?
            .unwrap_or(fallback_kind);
        let source_true = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind.clone(),
                span: path_span,
                ty: path_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source_false = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind,
                span: path_span,
                ty: path_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let mut true_env = narrowing::NarrowEnv::new();
        let mut false_env = narrowing::NarrowEnv::new();
        true_env.insert(
            path.clone(),
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: true_ty.clone(),
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(path_span)?,
                source: source_true,
            },
        );
        self.narrow_present_field(&mut true_env, &path, &true_ty, &field_name, path_span)?;
        false_env.insert(
            path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: false_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(path_span)?,
                source: source_false,
            },
        );
        Ok((true_env, false_env))
    }

    fn presence_member_field(&self, member: &Type, field: &str) -> Option<crate::ObjectField> {
        if !matches!(member.peel(), Type::Array(_) | Type::Tuple(_)) {
            return self.member_shape(member)?.get(field).cloned();
        }
        if crate::property_keys::canonical_number(field) {
            return Some(crate::ObjectField::optional(Type::Unknown));
        }
        (self.find_property(member, field).is_some() || self.find_method(member, field).is_some())
            .then(|| crate::ObjectField::required(Type::Unknown))
    }

    fn narrow_present_field(
        &mut self,
        env: &mut narrowing::NarrowEnv,
        receiver_path: &narrowing::ReferencePath,
        receiver_ty: &Type,
        field_name: &str,
        span: Span,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let members = match receiver_ty.peel() {
            Type::Union(members) => members.clone(),
            _ => vec![receiver_ty.clone()],
        };
        let Some(fields): Option<Vec<_>> = members
            .iter()
            .map(|member| self.member_shape(member)?.get(field_name).cloned())
            .collect()
        else {
            return Ok(());
        };
        // Presence does not rule out an explicitly stored undefined value.
        let narrowed_ty = Type::union(fields.iter().map(crate::ObjectField::read_ty).collect());
        let mut path = receiver_path.clone();
        path.chain
            .push(narrowing::PathElem::Field(field_name.to_string()));
        let Some(receiver_kind) = self.synthesize_unnarrowed_source(receiver_path, span)? else {
            return Ok(());
        };
        let receiver = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: receiver_kind,
                span,
                ty: receiver_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: crate::TypedExprKind::FieldAccess {
                    receiver,
                    name: Ident {
                        name: field_name.to_string(),
                        span,
                    },
                    private_name: None,
                },
                span,
                ty: Type::union(fields.iter().map(crate::ObjectField::read_ty).collect()),
            })
            .map_err(crate::typechecker::arena_failure)?;
        env.insert(
            path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(span)?,
                source,
            },
        );
        Ok(())
    }

    fn try_predicate_envs_literal_equality(
        &mut self,
        op: crate::BinOp,
        lhs_id: ExprId,
        rhs_id: ExprId,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        let lhs_lit = comparison_literal(&self.typed_ast, lhs_id)?;
        let rhs_lit = comparison_literal(&self.typed_ast, rhs_id)?;
        // The left side was read before the right one ran: if the right one
        // writes it (`a === f(a = "y")`), the comparison says nothing about the
        // value it holds now.
        let lhs_rewritten = self.is_written_within(lhs_id, rhs_id)?;
        match (lhs_lit, rhs_lit) {
            (None, Some(_) | None) if lhs_rewritten => Ok(None),
            (None, Some(lit)) => self.narrow_to_other_literal(op, lhs_id, rhs_id, lit),
            (Some(lit), None) => self.narrow_to_other_literal(op, rhs_id, lhs_id, lit),
            (None, None) => self.narrow_equal_to_value(op, lhs_id, rhs_id),
            (Some(lhs_lit), Some(_)) if lhs_rewritten => {
                self.narrow_to_other_literal(op, rhs_id, lhs_id, lhs_lit)
            }
            (Some(lhs_lit), Some(rhs_lit)) => {
                let lhs_envs = self.narrow_to_other_literal(op, lhs_id, rhs_id, rhs_lit)?;
                let rhs_envs = self.narrow_to_other_literal(op, rhs_id, lhs_id, lhs_lit)?;
                Ok(match (lhs_envs, rhs_envs) {
                    (Some((mut equal, mut unequal)), Some((other_equal, other_unequal))) => {
                        add_missing_views(&mut equal, other_equal);
                        add_missing_views(&mut unequal, other_unequal);
                        Some((equal, unequal))
                    }
                    (envs, other) => envs.or(other),
                })
            }
        }
    }

    /// Whether the reference `path_id` reads is written while `other_id` runs.
    /// An optional chain reads its base and everything below it.
    fn is_written_within(
        &self,
        path_id: ExprId,
        other_id: ExprId,
    ) -> Result<bool, crate::compiler_error::CompilerFailure> {
        let mut path_expr = self
            .typed_ast
            .try_expr(path_id)
            .map_err(crate::typechecker::arena_failure)?;
        let is_chain = if let crate::TypedExprKind::OptionalChain { base, .. } = &path_expr.kind {
            path_expr = self
                .typed_ast
                .try_expr(*base)
                .map_err(crate::typechecker::arena_failure)?;
            true
        } else {
            false
        };
        let Some(path) = self.expr_to_reference_path(path_expr)? else {
            return Ok(false);
        };
        let other_span = self
            .typed_ast
            .try_expr(other_id)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        Ok(self.last_write_spans.iter().any(|(written, write_span)| {
            (written.is_prefix_of(&path) || (is_chain && path.is_prefix_of(written)))
                && other_span.encloses(*write_span)
        }))
    }

    /// Narrows `path_id` compared with `other_id`, a value whose type is the
    /// literal `other_lit`, unless `path_id` is itself written out as a literal.
    fn narrow_to_other_literal(
        &mut self,
        op: crate::BinOp,
        path_id: ExprId,
        other_id: ExprId,
        other_lit: narrowing::LiteralValue,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        if is_written_literal(&self.typed_ast, path_id)? {
            return Ok(None);
        }
        let other_ty = &self
            .typed_ast
            .try_expr(other_id)
            .map_err(crate::typechecker::arena_failure)?
            .ty;
        let literal_ty = compared_literal_type(other_ty, &other_lit);
        self.narrow_equal_to_literal(op, path_id, other_lit, literal_ty)
    }

    /// Narrows a path compared with a value whose type is not one literal, as
    /// TypeScript does: where they are equal, the path holds a value both
    /// types allow. Where they differ nothing is known, since the value may be
    /// any member.
    fn narrow_equal_to_value(
        &mut self,
        op: crate::BinOp,
        lhs_id: ExprId,
        rhs_id: ExprId,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        // Where they are equal, each side holds a value the other allows.
        let equal = match (
            self.equal_to(lhs_id, rhs_id)?,
            self.equal_to(rhs_id, lhs_id)?,
        ) {
            (None, None) => return Ok(None),
            (Some(equal), None) | (None, Some(equal)) => equal,
            (Some(mut equal), Some(other)) => {
                add_missing_views(&mut equal, other);
                equal
            }
        };
        Ok(Some(if op == crate::BinOp::Eq {
            (equal, narrowing::NarrowEnv::new())
        } else {
            (narrowing::NarrowEnv::new(), equal)
        }))
    }

    /// The narrowing where `path_id` equals `value_id`, whose type is not one
    /// literal.
    fn equal_to(
        &mut self,
        path_id: ExprId,
        value_id: ExprId,
    ) -> Result<Option<narrowing::NarrowEnv>, crate::compiler_error::CompilerFailure> {
        match comparison_literal_union(&self.typed_ast, value_id)? {
            Some(literals) => self.equal_to_one_of(path_id, literals),
            None => self.equal_to_value_of(path_id, value_id),
        }
    }

    /// The narrowing where `path_id` equals one of `literals`: the join of
    /// its narrowing equal to each. This also narrows a discriminated union
    /// through its discriminant (`m.kind === x`).
    fn equal_to_one_of(
        &mut self,
        path_id: ExprId,
        literals: Vec<(narrowing::LiteralValue, Type)>,
    ) -> Result<Option<narrowing::NarrowEnv>, crate::compiler_error::CompilerFailure> {
        let mut equal: Option<narrowing::NarrowEnv> = None;
        for (literal, literal_ty) in literals {
            // A literal the path can't hold can't be the one it equals.
            let Some((literal_eq, _)) =
                self.narrow_equal_to_literal(crate::BinOp::Eq, path_id, literal, literal_ty)?
            else {
                continue;
            };
            equal = Some(match equal {
                None => literal_eq,
                Some(so_far) => {
                    narrowing::union_envs(
                        so_far,
                        std::collections::BTreeSet::new(),
                        literal_eq,
                        std::collections::BTreeSet::new(),
                    )
                    .0
                }
            });
        }
        Ok(equal)
    }

    /// The narrowing where `path_id` equals `value_id`, whose type is not a
    /// literal or a union of literals: the path keeps what it shares with the
    /// value's type, so `number | "a"` equal to `1 | string` is `1 | "a"`, and
    /// `E | null` equal to an `E` is `E`.
    fn equal_to_value_of(
        &mut self,
        path_id: ExprId,
        value_id: ExprId,
    ) -> Result<Option<narrowing::NarrowEnv>, crate::compiler_error::CompilerFailure> {
        let value_ty = self
            .typed_ast
            .try_expr(value_id)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        // A comparison with `null` or `undefined` has a narrowing of its own.
        if matches!(value_ty.peel(), Type::Null | Type::Undefined) {
            return Ok(None);
        }
        // TypeScript compares `null` as comparable to a type parameter, so
        // `x === y` with `x: T | null` and `y: T` leaves `x` as it was.
        if !matches!(value_ty.peel(), Type::Union(_))
            && narrowing::has_type_parameter_member(&value_ty)
        {
            return Ok(None);
        }
        let path_expr = self
            .typed_ast
            .try_expr(path_id)
            .map_err(crate::typechecker::arena_failure)?;
        if matches!(path_expr.kind, crate::TypedExprKind::OptionalChain { .. }) {
            // A chain that short-circuited is `undefined`, so equal to a value
            // that can't be, it ran to its end.
            if super::expr::type_admits_undefined(&value_ty, self.resolver()) {
                return Ok(None);
            }
            let result_facts = if super::expr::type_admits_null(&value_ty, self.resolver()) {
                narrowing::TypeFacts::NE_UNDEFINED
            } else {
                narrowing::TypeFacts::NE_NULL | narrowing::TypeFacts::NE_UNDEFINED
            };
            let env = self.optional_chain_reached_env(path_id, result_facts, |this, result| {
                this.equal_to_value_of(result, value_id)
            })?;
            return Ok(Some(env));
        }
        let Some(path) = self.expr_to_reference_path(path_expr)? else {
            return Ok(None);
        };
        if self.path_root_is_captured_mutator(&path) {
            return Ok(None);
        }
        let path_ty = self.narrowing_source_ty_at(path_id, path_expr)?;
        let path_span = path_expr.span;
        let fallback_kind = path_expr.kind.clone();
        let equal_ty = if matches!(path_ty.peel(), Type::Unknown) {
            unknown_equal_to(&value_ty, self.resolver())
        } else {
            self.shared_values(&path_ty, &value_ty)
        };
        if matches!(equal_ty, Type::Never) || equal_ty.peel() == path_ty.peel() {
            return Ok(None);
        }
        let source_kind = self
            .synthesize_unnarrowed_source(&path, path_span)?
            .unwrap_or(fallback_kind);
        let source = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind,
                span: path_span,
                ty: path_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let mut env = narrowing::NarrowEnv::new();
        env.insert(
            path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: narrowing::with_source_refinement(&path_ty, equal_ty),
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(path_span)?,
                source,
            },
        );
        Ok(Some(env))
    }

    /// The values `path_ty` and `value_ty` both allow, member by member, as
    /// TypeScript keeps them: a path member related to a value member stays,
    /// except that it gives way to a narrower unit value member (a literal, an
    /// enum, or `null`), so `number` and `1` share `1`, and `"a"` and `string`
    /// share `"a"`. An `Animal` compared with a `Dog` stays an `Animal`.
    /// Unrelated members share nothing.
    fn shared_values(&self, path_ty: &Type, value_ty: &Type) -> Type {
        let value_members = narrowing::union_members(value_ty);
        let mut shared = Vec::new();
        for member in narrowing::union_members(path_ty) {
            for value_member in &value_members {
                if super::assignable(member, value_member, self.resolver())
                    || self.objects_may_be_equal(member, value_member)
                {
                    shared.push(member.clone());
                } else if super::assignable(value_member, member, self.resolver()) {
                    let value_is_unit = narrowing::has_unit_member(value_member);
                    shared.push(if value_is_unit { *value_member } else { member }.clone());
                }
            }
        }
        Type::union(shared)
    }

    /// [`may_share_an_object`], unless a property both shapes require can't
    /// hold the same value in each (`kind: "a"` against `kind: "b"`).
    fn objects_may_be_equal(&self, left: &Type, right: &Type) -> bool {
        if !may_share_an_object(left, right) {
            return false;
        }
        match (self.member_shape(left), self.member_shape(right)) {
            (Some(left), Some(right)) => !have_disjoint_unit_property(&left, &right),
            _ => true,
        }
    }

    /// Narrows the path `path_id` compared with `literal`, whose type is
    /// `literal_ty`: its own literal type, or an enum member type.
    fn narrow_equal_to_literal(
        &mut self,
        op: crate::BinOp,
        path_id: ExprId,
        literal: narrowing::LiteralValue,
        literal_ty: Type,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        let path_expr = self
            .typed_ast
            .try_expr(path_id)
            .map_err(crate::typechecker::arena_failure)?;
        if matches!(path_expr.kind, crate::TypedExprKind::OptionalChain { .. }) {
            let chain_ty = path_expr.ty.clone();
            if let Some(envs) = self.narrow_optional_chain_discriminant(
                op,
                path_id,
                &narrowing::literal_type(&literal),
            )? {
                return Ok(Some(envs));
            }
            // A literal the chain can't produce can't be the one it equals,
            // so a join over a union's literals passes it by.
            let no_exclusions = std::collections::BTreeSet::new();
            if !narrowing::union_members(&chain_ty)
                .into_iter()
                .any(|member| {
                    narrowing::has_type_parameter_member(member)
                        || self
                            .split_by_literal(member, &literal, &literal_ty, &no_exclusions)
                            .0
                            .is_some()
                })
            {
                return Ok(None);
            }
            // Equal to a literal, the chain reached its end: nothing on it is
            // `null` or `undefined`, though the literal itself may be falsy.
            let reached = self.optional_chain_reached_env(
                path_id,
                narrowing::TypeFacts::NE_NULL | narrowing::TypeFacts::NE_UNDEFINED,
                |this, result| {
                    Ok(this
                        .narrow_equal_to_literal(crate::BinOp::Eq, result, literal, literal_ty)?
                        .map(|(equal, _)| equal))
                },
            )?;
            return Ok(Some(if op == crate::BinOp::Eq {
                (reached, narrowing::NarrowEnv::new())
            } else {
                (narrowing::NarrowEnv::new(), reached)
            }));
        }
        let Some(path) = self.expr_to_reference_path(path_expr)? else {
            return Ok(None);
        };
        if self.path_root_is_captured_mutator(&path) {
            return Ok(None);
        }
        let path_ty = self.narrowing_source_ty_at(path_id, path_expr)?;
        let path_span = path_expr.span;
        let path_kind = path_expr.kind.clone();

        // Prefer un-narrowed source so NarrowRegion doesn't depend on a chain shadow.
        let direct_source_kind = self
            .synthesize_unnarrowed_source(&path, path_span)?
            .unwrap_or_else(|| path_kind.clone());

        if path.chain.is_empty() {
            return self.narrow_direct_literal(
                op,
                path,
                path_ty,
                direct_source_kind,
                path_span,
                literal,
                literal_ty,
            );
        }

        self.narrow_literal_discriminant(
            op,
            path.clone(),
            path_ty.clone(),
            path_kind,
            path_span,
            literal.clone(),
            literal_ty.clone(),
        )?
        .map(|value| Ok(Some(value)))
        .unwrap_or_else(|| {
            Ok::<_, crate::compiler_error::CompilerFailure>({
                self.narrow_direct_literal(
                    op,
                    path,
                    path_ty,
                    direct_source_kind,
                    path_span,
                    literal,
                    literal_ty,
                )?
            })
        })
    }

    /// The object a discriminant read `path` tests, with the key it reads:
    /// `s.kind` tests `s` by its `kind` field, and `t[0]` tests `t` by position.
    fn discriminant_root(
        &mut self,
        path: &narrowing::ReferencePath,
        path_kind: &crate::TypedExprKind,
        path_span: Span,
    ) -> Result<Option<DiscriminantRoot>, crate::compiler_error::CompilerFailure> {
        use crate::TypedExprKind;
        Ok(Some(match path_kind {
            TypedExprKind::FieldAccess {
                receiver,
                name,
                private_name: _,
            } => {
                let receiver_expr = self
                    .typed_ast
                    .try_expr(*receiver)
                    .map_err(crate::typechecker::arena_failure)?;
                let Some(root_path) = self.expr_to_reference_path(receiver_expr)? else {
                    return Ok(None);
                };
                let receiver_ty = receiver_expr.ty.clone();
                let receiver_span = receiver_expr.span;
                let receiver_kind = receiver_expr.kind.clone();
                DiscriminantRoot {
                    path: root_path,
                    ty: receiver_ty,
                    span: receiver_span,
                    kind: receiver_kind,
                    key: DiscriminantKey::Field(name.name.clone()),
                    read_unnarrowed: true,
                }
            }
            TypedExprKind::IndexAccess { receiver, index } => {
                let receiver_expr = self
                    .typed_ast
                    .try_expr(*receiver)
                    .map_err(crate::typechecker::arena_failure)?;
                let Some(root_path) = self.expr_to_reference_path(receiver_expr)? else {
                    return Ok(None);
                };
                let receiver_ty = receiver_expr.ty.clone();
                let receiver_span = receiver_expr.span;
                let receiver_kind = receiver_expr.kind.clone();
                let Some(position) = index_position(
                    &self
                        .typed_ast
                        .try_expr(*index)
                        .map_err(crate::typechecker::arena_failure)?
                        .kind,
                ) else {
                    return Ok(None);
                };
                DiscriminantRoot {
                    path: root_path,
                    ty: receiver_ty,
                    span: receiver_span,
                    kind: receiver_kind,
                    key: DiscriminantKey::Position(position),
                    read_unnarrowed: true,
                }
            }
            TypedExprKind::LocalNarrowRef { .. } => {
                let disc_key = match match path.chain.last().cloned() {
                    Some(value) => value,
                    None => return Ok(None),
                } {
                    narrowing::PathElem::Field(name) => DiscriminantKey::Field(name),
                    narrowing::PathElem::Index(narrowing::LiteralValue::Number(n))
                        if n.0.is_finite() && n.0.fract() == 0.0 && n.0 >= 0.0 =>
                    {
                        DiscriminantKey::Position(n.0 as usize)
                    }
                    _ => return Ok(None),
                };
                let mut root_path = path.clone();
                root_path.chain.pop();
                let Some((root_ty, root_kind)) = self.derive_root_source(&root_path, path_span)?
                else {
                    return Ok(None);
                };
                DiscriminantRoot {
                    path: root_path,
                    ty: root_ty,
                    span: path_span,
                    kind: root_kind,
                    key: disc_key,
                    read_unnarrowed: false,
                }
            }
            _ => return Ok(None),
        }))
    }

    /// A source that reads `root`'s object. Building it adds expressions to
    /// the typed AST, so it waits until the root is known to narrow.
    fn discriminant_root_source(
        &mut self,
        root: &DiscriminantRoot,
    ) -> Result<crate::TypedExprKind, crate::compiler_error::CompilerFailure> {
        if !root.read_unnarrowed {
            return Ok(root.kind.clone());
        }
        Ok(self
            .synthesize_unnarrowed_source(&root.path, root.span)?
            .unwrap_or_else(|| root.kind.clone()))
    }

    #[allow(clippy::too_many_arguments)]
    fn narrow_literal_discriminant(
        &mut self,
        op: crate::BinOp,
        path: narrowing::ReferencePath,
        path_ty: Type,
        path_kind: crate::TypedExprKind,
        path_span: Span,
        literal: narrowing::LiteralValue,
        literal_ty: Type,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        let Some(root) = self.discriminant_root(&path, &path_kind, path_span)? else {
            return Ok(None);
        };
        let (root_path, root_ty, root_span) = (root.path.clone(), root.ty.clone(), root.span);
        let disc_key_from_path = &root.key;

        // Peel aliases so `type Shape = A | B` pattern-matches as union.
        let Type::Union(members) = root_ty.peel() else {
            return Ok(None);
        };
        let (matching, remaining) = match &disc_key_from_path {
            DiscriminantKey::Field(key_field) => {
                let value_ty = narrowing::literal_type(&literal);
                let Some(split) = self.discriminant_split(members, key_field, &value_ty) else {
                    return Ok(None);
                };
                split
            }
            DiscriminantKey::Position(pos) => {
                if let Some(table) = narrowing::tuple_position_discriminant(members, *pos) {
                    let Some(split) = table.partition(members, &literal) else {
                        return Ok(None);
                    };
                    split
                } else {
                    // A position some member holds more than one value at
                    // (`[null, string] | [boolean, number]`) still splits by
                    // what each member's element may hold.
                    let Some(element_tys) = discriminant_element_types(members, *pos) else {
                        return Ok(None);
                    };
                    let value_ty = narrowing::literal_type(&literal);
                    self.split_by_key_types(members, element_tys, &value_ty)
                }
            }
        };
        let root_kind = self.discriminant_root_source(&root)?;
        let (mut true_env, mut false_env) = self.root_discriminant_envs(
            op,
            root_path,
            root_ty,
            root_span,
            root_kind,
            (matching, remaining),
        )?;
        // Also narrow the field path: `s.kind` stays usable as a refined literal
        // and `excluded_literals` enables 3+-variant chain composition.
        let direct_source_kind = self
            .synthesize_unnarrowed_source(&path, path_span)?
            .unwrap_or(path_kind);
        if let Some((extra_true, extra_false)) = self.narrow_direct_literal(
            op,
            path,
            path_ty,
            direct_source_kind,
            path_span,
            literal,
            literal_ty,
        )? {
            for (p, v) in extra_true {
                true_env.insert(p, v);
            }
            for (p, v) in extra_false {
                false_env.insert(p, v);
            }
        }

        Ok(Some((true_env, false_env)))
    }

    /// The views a discriminant test puts on the tested object: the members
    /// `split` found equal to the literal on one side, the rest on the other.
    fn root_discriminant_envs(
        &mut self,
        op: crate::BinOp,
        root_path: narrowing::ReferencePath,
        root_ty: Type,
        root_span: Span,
        root_kind: crate::TypedExprKind,
        (matching, remaining): (Vec<Type>, Vec<Type>),
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        use crate::BinOp;
        let matched_variant = Type::union(matching);
        let remaining_ty = Type::union(remaining);

        let (true_root_ty, false_root_ty) = match op {
            BinOp::Eq => (matched_variant, remaining_ty),
            BinOp::NotEq => (remaining_ty, matched_variant),
            _ => {
                return Err(super::inference_failure(
                    "non-equality operator reached predicate narrowing",
                ));
            }
        };

        let true_root_ty = narrowing::with_source_refinement(&root_ty, true_root_ty);
        let false_root_ty = narrowing::with_source_refinement(&root_ty, false_root_ty);
        let source_true = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: root_kind.clone(),
                span: root_span,
                ty: root_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source_false = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: root_kind,
                span: root_span,
                ty: root_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let mut true_env = narrowing::NarrowEnv::new();
        let mut false_env = narrowing::NarrowEnv::new();
        true_env.insert(
            root_path.clone(),
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: true_root_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(root_span)?,
                source: source_true,
            },
        );
        false_env.insert(
            root_path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: false_root_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(root_span)?,
                source: source_false,
            },
        );
        Ok((true_env, false_env))
    }

    /// `x?.key === literal` (or `=== null`, `=== undefined`): a discriminant
    /// test on `x`, whose chain is `undefined` when `x` is `null` or
    /// `undefined`. Only `x` narrows; `x.key` has no reading where `x` is absent.
    fn narrow_optional_chain_discriminant(
        &mut self,
        op: crate::BinOp,
        chain: ExprId,
        literal_ty: &Type,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        use crate::{TypedChainPart, TypedExprKind};
        let TypedExprKind::OptionalChain { base, parts } = self
            .typed_ast
            .try_expr(chain)
            .map_err(crate::typechecker::arena_failure)?
            .kind
            .clone()
        else {
            return Ok(None);
        };
        let [
            TypedChainPart::Field {
                name,
                optional: true,
                ..
            },
        ] = parts.as_slice()
        else {
            return Ok(None);
        };
        let base_expr = self
            .typed_ast
            .try_expr(base)
            .map_err(crate::typechecker::arena_failure)?
            .clone();
        let Some(root_path) = self.expr_to_reference_path(&base_expr)? else {
            return Ok(None);
        };
        if self.path_root_is_captured_mutator(&root_path) {
            return Ok(None);
        }
        let root_ty = self.narrowing_source_ty(&base_expr)?;
        let Type::Union(members) = root_ty.peel() else {
            return Ok(None);
        };
        let Some(split) = self.discriminant_split(members, &name.name, literal_ty) else {
            return Ok(None);
        };
        let root_kind = self
            .synthesize_unnarrowed_source(&root_path, base_expr.span)?
            .unwrap_or(base_expr.kind);
        self.root_discriminant_envs(op, root_path, root_ty, base_expr.span, root_kind, split)
            .map(Some)
    }

    /// The members of a union `x.key === literal` keeps, and those
    /// `x.key !== literal` keeps, as TypeScript narrows by a discriminant:
    /// a member stays on the equal side when its `key` can hold the literal,
    /// and leaves the unequal side only when its `key` is that literal alone.
    /// A `null` or `undefined` member is reached through `x?.key`, which is
    /// then `undefined`: equal to an `undefined` literal and to nothing else.
    /// None unless
    /// some member types `key` with a literal, which makes it a discriminant.
    fn discriminant_split(
        &self,
        members: &[Type],
        key: &str,
        literal_ty: &Type,
    ) -> Option<(Vec<Type>, Vec<Type>)> {
        let field_tys = self.discriminant_field_types(members, key)?;
        Some(self.split_by_key_types(members, field_tys, literal_ty))
    }

    /// The members whose discriminant field or element, typed `key_tys`
    /// member by member, may equal `literal_ty`'s value, and those whose
    /// discriminant may differ.
    fn split_by_key_types(
        &self,
        members: &[Type],
        key_tys: Vec<Option<Type>>,
        literal_ty: &Type,
    ) -> (Vec<Type>, Vec<Type>) {
        let mut equal = Vec::new();
        let mut unequal = Vec::new();
        for (member, field_ty) in members.iter().zip(key_tys) {
            let Some(field_ty) = field_ty else {
                if matches!(literal_ty, Type::Undefined) {
                    equal.push(member.clone());
                } else {
                    unequal.push(member.clone());
                }
                continue;
            };
            if self.field_may_hold(&field_ty, literal_ty) {
                equal.push(member.clone());
            }
            // An enum member type `E.A` is the literal of its value alone.
            let is_only_literal = field_ty.peel() == literal_ty
                || narrowing::unit_literal_value(&field_ty)
                    .is_some_and(|value| narrowing::unit_literal_value(literal_ty) == Some(value));
            if !is_only_literal {
                unequal.push(member.clone());
            }
        }
        (equal, unequal)
    }

    /// Whether a discriminant field typed `field_ty` can hold `literal_ty`'s
    /// value: an enum holds the literals of its members' values, which is the
    /// type a `case K.A` label has.
    fn field_may_hold(&self, field_ty: &Type, literal_ty: &Type) -> bool {
        narrowing::union_members(field_ty)
            .into_iter()
            .any(|member| {
                super::assignable(literal_ty, member, self.resolver())
                    || super::comparable::enum_admits_literal(
                        member.peel(),
                        literal_ty,
                        self.resolver(),
                    )
                    .unwrap_or(false)
            })
    }

    /// Each member's `key` type, or None for a `null` or `undefined` member, when `key` is a
    /// discriminant: every other member has it, the members type it
    /// differently, some with a unit type, and none with a type parameter
    /// (which TypeScript never treats as a discriminant).
    pub(super) fn discriminant_field_types(
        &self,
        members: &[Type],
        key: &str,
    ) -> Option<Vec<Option<Type>>> {
        let mut has_unit_member = false;
        let mut field_tys = Vec::with_capacity(members.len());
        for member in members {
            if matches!(member.peel(), Type::Null | Type::Undefined) {
                field_tys.push(None);
                continue;
            }
            let field_ty = self.member_shape(member)?.get(key)?.read_ty();
            if narrowing::has_type_parameter_member(&field_ty) {
                return None;
            }
            has_unit_member |= narrowing::has_unit_member(&field_ty);
            field_tys.push(Some(field_ty));
        }
        let mut present = field_tys.iter().flatten();
        let first = present.next()?;
        let is_uniform = present.all(|field_ty| field_ty == first);
        (has_unit_member && !is_uniform).then_some(field_tys)
    }

    #[allow(clippy::too_many_arguments)]
    fn narrow_direct_literal(
        &mut self,
        op: crate::BinOp,
        path: narrowing::ReferencePath,
        path_ty: Type,
        path_kind: crate::TypedExprKind,
        path_span: Span,
        literal: narrowing::LiteralValue,
        literal_ty: Type,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        use crate::BinOp;
        let members = match path_ty.peel() {
            Type::Union(members) => members.as_slice(),
            ty => std::slice::from_ref(ty),
        };
        let mut excluded = self.known_exclusions(&path);
        excluded.insert(literal.clone());
        let mut matched: Vec<Type> = Vec::new();
        let mut remaining: Vec<Type> = Vec::new();
        for member in members {
            let (equal, unequal) = self.split_by_literal(member, &literal, &literal_ty, &excluded);
            matched.extend(equal);
            remaining.extend(unequal);
        }
        if matched.is_empty() {
            // Predicate is statically false — typechecker accepted
            // the comparison anyway. Skip narrowing.
            return Ok(None);
        }
        // A side that keeps every member keeps the type as written, alias
        // included.
        let matched_ty = if matched == members {
            path_ty.clone()
        } else {
            Type::union(matched)
        };
        // Unequal, a path that can only be the literal holds no value.
        let remaining_ty = if remaining.is_empty() {
            narrowing::RULED_OUT
        } else if remaining == members {
            path_ty.clone()
        } else {
            Type::union(remaining)
        };
        let (true_ty, false_ty) = match op {
            BinOp::Eq => (matched_ty, remaining_ty),
            BinOp::NotEq => (remaining_ty, matched_ty),
            _ => {
                return Err(super::inference_failure(
                    "non-equality operator reached predicate narrowing",
                ));
            }
        };

        let refine = |ty: Type| {
            if narrowing::is_ruled_out(&ty) {
                ty
            } else {
                narrowing::with_source_refinement(&path_ty, ty)
            }
        };
        let true_ty = refine(true_ty);
        let false_ty = refine(false_ty);
        let source_true = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: path_kind.clone(),
                span: path_span,
                ty: path_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source_false = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: path_kind,
                span: path_span,
                ty: path_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let mut true_env = narrowing::NarrowEnv::new();
        let mut false_env = narrowing::NarrowEnv::new();
        let (true_excluded, false_excluded) = if op == BinOp::NotEq {
            (excluded, std::collections::BTreeSet::new())
        } else {
            (std::collections::BTreeSet::new(), excluded)
        };
        true_env.insert(
            path.clone(),
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: true_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: true_excluded,
                binding: self.mint_narrow_binding(path_span)?,
                source: source_true,
            },
        );
        false_env.insert(
            path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: false_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: false_excluded,
                binding: self.mint_narrow_binding(path_span)?,
                source: source_false,
            },
        );
        Ok(Some((true_env, false_env)))
    }

    /// [`Self::split_by_literal`] for an enum, which is the union of its
    /// members: equal, the value is the member holding `literal`, and unequal,
    /// one of the members whose value hasn't been ruled out. None unless a
    /// member of `member` holds `literal`.
    fn split_enum_by_literal(
        &self,
        member: &Type,
        literal: &narrowing::LiteralValue,
        excluded: &std::collections::BTreeSet<narrowing::LiteralValue>,
    ) -> Option<(Option<Type>, Option<Type>)> {
        let members = super::comparable::enum_member_types(member.peel(), self.resolver())?;
        let holding = |keep: &dyn Fn(&narrowing::LiteralValue) -> bool| -> Vec<Type> {
            members
                .iter()
                .filter(|m| narrowing::LiteralValue::of_enum_member(m).is_some_and(|v| keep(&v)))
                .cloned()
                .collect()
        };
        let equal = holding(&|value| value == literal);
        if equal.is_empty() {
            return None;
        }
        let unequal = holding(&|value| !excluded.contains(value));
        let unequal = if unequal.is_empty() {
            None
        } else if unequal.len() == members.len() {
            Some(member.clone())
        } else {
            Some(Type::union(unequal))
        };
        Some((Some(Type::union(equal)), unequal))
    }

    /// What `member` leaves when the value equals `literal`, and when it
    /// doesn't, given the literals already ruled out with it (`excluded`).
    fn split_by_literal(
        &self,
        member: &Type,
        literal: &narrowing::LiteralValue,
        compared_ty: &Type,
        excluded: &std::collections::BTreeSet<narrowing::LiteralValue>,
    ) -> (Option<Type>, Option<Type>) {
        let literal_ty = literal_to_type(literal);
        if let Some(value) = narrowing::LiteralValue::of_enum_member(member) {
            return if value == *literal {
                (Some(member.clone()), None)
            } else {
                (None, Some(member.clone()))
            };
        }
        if let Some(split) = self.split_enum_by_literal(member, literal, excluded) {
            return split;
        }
        if let Some(values) = super::comparable::enum_literal_values(member.peel(), self.resolver())
            && values.contains(literal)
        {
            // An enum of one member is that member's type: equal, the value
            // keeps it, and unequal, it leaves once that value is ruled out.
            let all_excluded = values.iter().all(|value| excluded.contains(value));
            return (
                Some(member.clone()),
                (!all_excluded).then(|| member.clone()),
            );
        }
        if member.peel() == &literal_ty {
            return (Some(member.clone()), None);
        }
        if let (Type::Boolean, narrowing::LiteralValue::Boolean(value)) = (member.peel(), literal) {
            // `boolean` is `true | false`: `b === true` leaves `false`.
            return (Some(literal_ty), Some(Type::BooleanLiteral(!value)));
        }
        // Comparison with `null` or `undefined` is always allowed, but neither
        // equals a literal of another type.
        let equal = if matches!(member.peel(), Type::Null | Type::Undefined | Type::Void) {
            None
        } else if matches!(member.peel(), Type::Unknown)
            || member.is_empty_object()
            || member.peel() == &literal_ty.widen_literal()
        {
            // As in TypeScript, the value's own type replaces a type that
            // holds it: equal to `E.A`, an `unknown` is `E.A`, not `0`.
            Some(compared_ty.clone())
        } else if !narrowing::has_erased_member(member)
            && super::comparable::comparable(member, &literal_ty, self.resolver())
        {
            // As in TypeScript, a member that can be compared with the literal
            // (a weak object type a string matches) stays.
            Some(member.clone())
        } else {
            None
        };
        (equal, Some(member.clone()))
    }

    fn predicate_envs_typeof_tag(
        &mut self,
        value_id: ExprId,
        facts: narrowing::TypeFacts,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        if facts.is_empty() {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        }
        if matches!(
            self.typed_ast
                .try_expr(value_id)
                .map_err(crate::typechecker::arena_failure)?
                .kind,
            crate::TypedExprKind::OptionalChain { .. }
        ) {
            return self.optional_chain_typeof_envs(value_id, facts);
        }
        let (mut true_env, mut false_env) = self.predicate_envs_from_facts(value_id, facts)?;
        self.predicate_envs_tuple_typeof_rollup(value_id, facts, &mut true_env, &mut false_env)?;
        Ok((true_env, false_env))
    }

    /// `typeof o?.foo` names a type other than `"undefined"` only where the
    /// chain ran to its end, and `"undefined"` wherever it short-circuited.
    fn optional_chain_typeof_envs(
        &mut self,
        chain_id: ExprId,
        facts: narrowing::TypeFacts,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        if facts == narrowing::TypeFacts::IS_UNDEFINED {
            let reached =
                self.optional_chain_present_env(chain_id, narrowing::TypeFacts::NE_UNDEFINED)?;
            return Ok((narrowing::NarrowEnv::new(), reached));
        }
        // `typeof null` is `"object"`, so only the facts say the result isn't `null`.
        let reached = self.optional_chain_reached_env(
            chain_id,
            narrowing::TypeFacts::NE_UNDEFINED,
            |this, result| Ok(Some(this.predicate_envs_from_facts(result, facts)?.0)),
        )?;
        Ok((reached, narrowing::NarrowEnv::new()))
    }

    fn predicate_envs_tuple_typeof_rollup(
        &mut self,
        value_id: ExprId,
        facts: narrowing::TypeFacts,
        true_env: &mut narrowing::NarrowEnv,
        false_env: &mut narrowing::NarrowEnv,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let value_expr = self
            .typed_ast
            .try_expr(value_id)
            .map_err(crate::typechecker::arena_failure)?;
        let crate::TypedExprKind::IndexAccess { receiver, index } = &value_expr.kind else {
            return Ok(());
        };
        let Some(position) = index_position(
            &self
                .typed_ast
                .try_expr(*index)
                .map_err(crate::typechecker::arena_failure)?
                .kind,
        ) else {
            return Ok(());
        };
        let receiver_expr = self
            .typed_ast
            .try_expr(*receiver)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(root_path) = self.expr_to_reference_path(receiver_expr)? else {
            return Ok(());
        };
        if self.path_root_is_captured_mutator(&root_path) {
            return Ok(());
        }
        let root_ty = receiver_expr.ty.clone();
        let Type::Union(members) = root_ty.peel() else {
            return Ok(());
        };
        if !members.iter().all(|m| matches!(m.peel(), Type::Tuple(_))) {
            return Ok(());
        }
        let resolver = self.resolver();
        let mut matching: Vec<Type> = Vec::new();
        let mut non_matching: Vec<Type> = Vec::new();
        for m in members {
            let Type::Tuple(elems) = m.peel() else {
                continue;
            };
            let Some(elem) = elems.element_at(position) else {
                continue;
            };
            let read_ty =
                crate::ObjectField::widen_optional(position >= elems.required_len(), elem);
            if !matches!(
                narrowing::intersect_with_types(&read_ty, facts, Some(resolver)),
                Type::Error | Type::Never
            ) {
                matching.push(m.clone());
            }
            if !matches!(
                narrowing::subtract_types(&read_ty, facts, Some(resolver)),
                Type::Error | Type::Never
            ) {
                non_matching.push(m.clone());
            }
        }
        let receiver_span = receiver_expr.span;
        let fallback_kind = receiver_expr.kind.clone();
        let root_kind = self
            .synthesize_unnarrowed_source(&root_path, receiver_span)?
            .unwrap_or(fallback_kind);
        let true_root_ty = Type::union(matching);
        let false_root_ty = Type::union(non_matching);
        let true_root_ty = narrowing::with_source_refinement(&root_ty, true_root_ty);
        let false_root_ty = narrowing::with_source_refinement(&root_ty, false_root_ty);
        let source_true = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: root_kind.clone(),
                span: receiver_span,
                ty: root_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source_false = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: root_kind,
                span: receiver_span,
                ty: root_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        true_env.insert(
            root_path.clone(),
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: true_root_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(receiver_span)?,
                source: source_true,
            },
        );
        false_env.insert(
            root_path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: false_root_ty,
                facts: narrowing::TypeFacts::EMPTY,
                excluded_literals: std::collections::BTreeSet::new(),
                binding: self.mint_narrow_binding(receiver_span)?,
                source: source_false,
            },
        );
        Ok(())
    }

    fn predicate_envs_from_facts(
        &mut self,
        value_id: ExprId,
        facts: narrowing::TypeFacts,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let value_expr = self
            .typed_ast
            .try_expr(value_id)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(path) = self.expr_to_reference_path(value_expr)? else {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        };
        let exclusions = self.known_exclusions(&path);
        if self.path_root_is_captured_mutator(&path) {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        }
        let from_ty = self.narrowing_source_ty_at(value_id, value_expr)?;
        let value_span = value_expr.span;
        let fallback_kind = value_expr.kind.clone();

        let resolver = self.resolver();
        let true_ty = narrowing::intersect_with_types(&from_ty, facts, Some(resolver));
        let false_ty = narrowing::subtract_types(&from_ty, facts, Some(resolver));

        let true_facts = facts;
        // False-branch facts left EMPTY — `narrowed_ty` is load-bearing; `facts` only
        // consulted for EQ_NULL/NE_NULL.
        let false_facts = narrowing::TypeFacts::EMPTY;

        let source_kind = self
            .synthesize_unnarrowed_source(&path, value_span)?
            .unwrap_or(fallback_kind);
        let source_true = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind.clone(),
                span: value_span,
                ty: from_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let source_false = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: source_kind,
                span: value_span,
                ty: from_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let mut true_env = narrowing::NarrowEnv::new();
        let mut false_env = narrowing::NarrowEnv::new();
        true_env.insert(
            path.clone(),
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: true_ty,
                facts: true_facts,
                excluded_literals: exclusions.clone(),
                binding: self.mint_narrow_binding(value_span)?,
                source: source_true,
            },
        );
        false_env.insert(
            path,
            narrowing::NarrowedView {
                evolving: None,
                narrowed_ty: false_ty,
                facts: false_facts,
                excluded_literals: exclusions.clone(),
                binding: self.mint_narrow_binding(value_span)?,
                source: source_false,
            },
        );
        Ok((true_env, false_env))
    }

    /// Bare-path condition (`if (x)`): JS truthiness. Each branch inserts a
    /// view only when it actually refines the type — `string | null` narrows to
    /// `string` in the true branch, but the false branch stays `string | null`
    /// (`""` is falsy but not null), so no view is minted there. A no-op view
    /// would also reference an inner narrowing's binding that's out of scope
    /// at NarrowRegion entry.
    fn predicate_envs_truthiness(
        &mut self,
        path_expr_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let (mut true_env, mut false_env) = self.predicate_envs_truthiness_of_path(path_expr_id)?;
        // `(z = x)` has the value of `x`, so testing it tests `x` too, unless
        // the write replaced what `x` reads from.
        let Some((target, value)) = self.assignment_target_and_value(path_expr_id)? else {
            return Ok((true_env, false_env));
        };
        let value_expr = self
            .typed_ast
            .try_expr(value)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(value_path) = self.expr_to_reference_path(value_expr)? else {
            return Ok((true_env, false_env));
        };
        if target.is_prefix_of(&value_path) {
            return Ok((true_env, false_env));
        }
        let (value_true, value_false) = self.predicate_envs_truthiness(value)?;
        for (env, value_env) in [(&mut true_env, value_true), (&mut false_env, value_false)] {
            for (path, view) in value_env {
                env.entry(path).or_insert(view);
            }
        }
        Ok((true_env, false_env))
    }

    /// The path an assignment expression writes and the value it writes.
    fn assignment_target_and_value(
        &self,
        expr_id: ExprId,
    ) -> Result<Option<(narrowing::ReferencePath, ExprId)>, crate::compiler_error::CompilerFailure>
    {
        let crate::TypedExprKind::Sequence { stmts, .. } = &self
            .typed_ast
            .try_expr(expr_id)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            return Ok(None);
        };
        let Some(&last) = stmts.last() else {
            return Ok(None);
        };
        let value = match &self
            .typed_ast
            .try_stmt(last)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        {
            crate::TypedStmtKind::AssignLocal { value, .. }
            | crate::TypedStmtKind::AssignGlobal { value, .. } => *value,
            _ => return Ok(None),
        };
        let stmts = stmts.clone();
        let Some(target) = self.sequence_binding_path(&stmts)? else {
            return Ok(None);
        };
        Ok(Some((target, self.held_value(&stmts, value)?)))
    }

    /// The expression a sequence's temporary `value` holds, when `value`
    /// reads one the sequence declares; otherwise `value` itself.
    fn held_value(
        &self,
        stmts: &[crate::StmtId],
        value: ExprId,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let crate::TypedExprKind::LocalRef { ident, .. } = &self
            .typed_ast
            .try_expr(value)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            return Ok(value);
        };
        for &stmt in stmts {
            if let crate::TypedStmtKind::Const {
                name, value: held, ..
            } = &self
                .typed_ast
                .try_stmt(stmt)
                .map_err(crate::typechecker::arena_failure)?
                .kind
                && name.name == ident.name
            {
                return Ok(*held);
            }
        }
        Ok(value)
    }

    fn predicate_envs_truthiness_of_path(
        &mut self,
        path_expr_id: ExprId,
    ) -> Result<(narrowing::NarrowEnv, narrowing::NarrowEnv), crate::compiler_error::CompilerFailure>
    {
        let path_expr = self
            .typed_ast
            .try_expr(path_expr_id)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(path) = self.expr_to_reference_path(path_expr)? else {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        };
        if self.path_root_is_captured_mutator(&path) {
            return Ok((narrowing::NarrowEnv::new(), narrowing::NarrowEnv::new()));
        }
        let from_ty = self.narrowing_source_ty_at(path_expr_id, path_expr)?;
        let span = path_expr.span;
        let fallback_kind = path_expr.kind.clone();

        // `if (r.ok)` on a union tagged `ok: true` / `ok: false` tests the tag
        // exactly as `r.ok === true` does, and narrows `r` the same way.
        if !path.chain.is_empty()
            && matches!(from_ty.peel(), Type::Boolean)
            && let Some(envs) = self.narrow_literal_discriminant(
                crate::BinOp::Eq,
                path.clone(),
                from_ty.clone(),
                fallback_kind.clone(),
                span,
                narrowing::LiteralValue::Boolean(true),
                Type::BooleanLiteral(true),
            )?
        {
            return Ok(envs);
        }

        let root_envs = self.truthiness_discriminant_envs(&path, &fallback_kind, span)?;

        let resolver = self.resolver();
        let true_ty =
            narrowing::intersect_with_types(&from_ty, narrowing::TypeFacts::TRUTHY, Some(resolver));
        let false_ty =
            narrowing::intersect_with_types(&from_ty, narrowing::TypeFacts::FALSY, Some(resolver));
        // An outcome a local's type can't take makes it `never` there (a
        // ruled-out view), when every member of the type is always truthy or
        // always falsy: an object is never falsy, as `null` is never truthy.
        let assigns = matches!(fallback_kind, crate::TypedExprKind::Sequence { .. });
        let empty_is_never =
            self.rules_out_to_never(&path) && narrowing::has_known_truthiness(&from_ty) && !assigns;
        // An assignment tested for truthiness (`c && (x = 10)`) narrows its
        // target to the assigned value where the test holds, even when the
        // test itself rules nothing out: an operand that may not run doesn't
        // keep the narrowing its write installs.
        let refines = |ty: &Type| {
            let possible = empty_is_never || !narrowing::is_ruled_out(ty);
            let narrower = assigns || ty.peel() != from_ty.peel();
            possible && narrower
        };
        let (mut true_env, mut false_env) = root_envs.unwrap_or_default();

        if !refines(&true_ty) && !refines(&false_ty) {
            return Ok((true_env, false_env));
        }

        // A falsy outcome proves `x === null` only when null is the sole falsy
        // value the type can hold.
        let false_facts = if narrowing::falsy_values_are_only_null(&from_ty) {
            narrowing::TypeFacts::FALSY | narrowing::TypeFacts::EQ_NULL
        } else {
            narrowing::TypeFacts::FALSY
        };

        let source_kind = self
            .synthesize_unnarrowed_source(&path, span)?
            .unwrap_or(fallback_kind);
        for (env, ty, facts) in [
            (
                &mut true_env,
                true_ty,
                narrowing::TypeFacts::TRUTHY
                    | narrowing::TypeFacts::NE_NULL
                    | narrowing::TypeFacts::NE_UNDEFINED,
            ),
            (&mut false_env, false_ty, false_facts),
        ] {
            if !refines(&ty) {
                continue;
            }
            let source = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind: source_kind.clone(),
                    span,
                    ty: from_ty.clone(),
                })
                .map_err(crate::typechecker::arena_failure)?;
            env.insert(
                path.clone(),
                narrowing::NarrowedView {
                    evolving: None,
                    narrowed_ty: ty,
                    facts,
                    excluded_literals: self.known_exclusions(&path),
                    binding: self.mint_narrow_binding(span)?,
                    source,
                },
            );
        }
        Ok((true_env, false_env))
    }

    /// `if (x.error)` where `error` is a discriminant (`null` in one member,
    /// an object in another) narrows `x` to the members whose `error` can be
    /// truthy, and `!x.error` to those whose `error` can be falsy.
    fn truthiness_discriminant_envs(
        &mut self,
        path: &narrowing::ReferencePath,
        path_kind: &crate::TypedExprKind,
        path_span: Span,
    ) -> Result<
        Option<(narrowing::NarrowEnv, narrowing::NarrowEnv)>,
        crate::compiler_error::CompilerFailure,
    > {
        let Some(root) = self.discriminant_root(path, path_kind, path_span)? else {
            return Ok(None);
        };
        let Type::Union(members) = root.ty.peel() else {
            return Ok(None);
        };
        let mut is_discriminant = false;
        let mut truthy = Vec::new();
        let mut falsy = Vec::new();
        for member in members {
            let Some(field_ty) = self.discriminant_read_ty(member, &root.key) else {
                return Ok(None);
            };
            is_discriminant |= narrowing::has_unit_member(&field_ty);
            let resolver = self.resolver();
            let can_be = |facts| {
                !matches!(
                    narrowing::intersect_with_types(&field_ty, facts, Some(resolver)).peel(),
                    Type::Error | Type::Never
                )
            };
            if can_be(narrowing::TypeFacts::TRUTHY) {
                truthy.push(member.clone());
            }
            if can_be(narrowing::TypeFacts::FALSY) {
                falsy.push(member.clone());
            }
        }
        if !is_discriminant || (truthy.len() == members.len() && falsy.len() == members.len()) {
            return Ok(None);
        }
        let root_kind = self.discriminant_root_source(&root)?;
        self.root_discriminant_envs(
            crate::BinOp::Eq,
            root.path,
            root.ty.clone(),
            root.span,
            root_kind,
            (truthy, falsy),
        )
        .map(Some)
    }

    /// The type `member` reads at `key`: a field's read type, or a tuple's
    /// element, `undefined` past its end.
    fn discriminant_read_ty(&self, member: &Type, key: &DiscriminantKey) -> Option<Type> {
        match key {
            DiscriminantKey::Field(name) => self
                .member_shape(member)
                .and_then(|shape| shape.get(name).map(crate::ObjectField::read_ty)),
            DiscriminantKey::Position(position) => tuple_element_read_ty(member, *position),
        }
    }

    /// Leading `#` prevents collision with user identifiers (first-char rule: `[A-Za-z_$]`).
    pub(super) fn mint_narrow_binding(&mut self, span: Span) -> Result<Ident, CompilerFailure> {
        let n = self.next_narrow_counter;
        self.next_narrow_counter =
            self.next_narrow_counter
                .checked_add(1)
                .ok_or_else(|| CompilerFailure::Limit {
                    stage: crate::compiler_error::CompilerStage::Infer,
                    span: Some(span),
                    message: "narrowing binding capacity exceeded".into(),
                    help: Vec::new(),
                })?;
        Ok(Ident {
            name: format!("#narrow_{n}"),
            span,
        })
    }

    /// Builds an expression for `path` that bypasses chain-shadow `Narrowed` wrappers.
    /// Codegen evaluates this at NarrowRegion entry to seed the shadow local.
    pub(super) fn synthesize_unnarrowed_source(
        &mut self,
        path: &narrowing::ReferencePath,
        path_span: Span,
    ) -> Result<Option<crate::TypedExprKind>, crate::compiler_error::CompilerFailure> {
        if path.chain.is_empty() {
            return Ok(Some(match &path.root {
                narrowing::BindingId::Local { name, .. } => {
                    let Some(entry) = self.scopes.get(name) else {
                        return Ok(None);
                    };
                    let ty = entry.ty.clone();
                    let storage_ty = entry.storage_type().clone();
                    self.local_storage_read(
                        Ident {
                            name: name.clone(),
                            span: path_span,
                        },
                        &storage_ty,
                        &ty,
                    )?
                }
                narrowing::BindingId::Global(mangled) => crate::TypedExprKind::GlobalRef {
                    mangled: mangled.clone(),
                    name: Ident {
                        name: mangled
                            .as_str()
                            .rsplit('#')
                            .next()
                            .unwrap_or(mangled.as_str())
                            .to_string(),
                        span: path_span,
                    },
                },
                narrowing::BindingId::This => crate::TypedExprKind::This,
            }));
        }
        let mut receiver_path = path.clone();
        let Some(last_field) = receiver_path.chain.pop() else {
            return Ok(None);
        };
        let narrowing::PathElem::Field(field_name) = last_field else {
            return Ok(None);
        };
        let Some(receiver_kind) = self.synthesize_unnarrowed_source(&receiver_path, path_span)?
        else {
            return Ok(None);
        };
        let Some(receiver_ty) = self.derive_type_for_reference_path(&receiver_path) else {
            return Ok(None);
        };
        let receiver_id = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: receiver_kind,
                span: path_span,
                ty: receiver_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok(self
            .synthesize_path_step(
                receiver_id,
                &receiver_ty,
                &narrowing::PathElem::Field(field_name),
                path_span,
            )?
            .map(|(kind, _)| kind))
    }

    /// Receiver type for a synthesized narrow source, rebuilt from declared
    /// types. Each hop drops `null`: the guard has already proved every prefix
    /// non-null wherever this source runs. Rebuilt reads retain the receiver's
    /// structural field access or direct host-property dispatch.
    fn derive_type_for_reference_path(&self, path: &narrowing::ReferencePath) -> Option<Type> {
        let root_ty = match &path.root {
            narrowing::BindingId::Local { name, .. } => self.scopes.get(name)?.ty.clone(),
            narrowing::BindingId::This => self.current_class.clone()?,
            narrowing::BindingId::Global(_) => return None,
        };
        let mut ty = super::narrow_scopes::non_null_form(root_ty)?;
        for elem in &path.chain {
            match elem {
                narrowing::PathElem::Field(name) => {
                    let field_ty = self.narrow_source_field_ty(&ty, name)?;
                    ty = super::narrow_scopes::non_null_form(field_ty)?;
                }
                narrowing::PathElem::Index(_) | narrowing::PathElem::Key(..) => return None,
            }
        }
        Some(ty)
    }

    pub(super) fn derive_root_source(
        &mut self,
        root_path: &narrowing::ReferencePath,
        fallback_span: Span,
    ) -> Result<Option<(Type, crate::TypedExprKind)>, CompilerFailure> {
        if let Some(view) = self.lookup_narrowed_view(root_path) {
            return Ok(Some((
                view.narrowed_ty.clone(),
                crate::TypedExprKind::LocalNarrowRef {
                    binding: view.binding.clone(),
                    path: root_path.clone(),
                },
            )));
        }
        if !root_path.chain.is_empty() {
            return Ok(None);
        }
        Ok(match &root_path.root {
            narrowing::BindingId::Local { name, .. } => {
                let Some(entry) = self.scopes.get(name) else {
                    return Ok(None);
                };
                let ty = entry.ty.clone();
                let storage_ty = entry.storage_type().clone();
                let ident = Ident {
                    name: name.clone(),
                    span: fallback_span,
                };
                let kind = self.local_storage_read(ident, &storage_ty, &ty)?;
                Some((ty, kind))
            }
            narrowing::BindingId::This => self
                .current_class
                .clone()
                .map(|ty| (ty, crate::TypedExprKind::This)),
            narrowing::BindingId::Global(_) => None,
        })
    }

    pub(super) fn lookup_tombstone(
        &self,
        path: &narrowing::ReferencePath,
    ) -> Option<narrowing::InvalidationReason> {
        self.tombstone_scopes
            .iter()
            .rev()
            .find_map(|frame| tombstone_covering(frame, path).cloned())
    }

    /// Inner-out, stopping at the first frame that either narrows `path` or
    /// tombstones it. A tombstone shadows an outer frame's narrowing rather than
    /// deleting it: the write that killed the guard belongs to *this* frame, so
    /// the kill has to disappear with the frame — an `if` arm's write must not
    /// reach the `else` arm, which never ran it. Carrying the kill past the frame
    /// is `assigned_scopes`' job, at the join.
    pub(super) fn lookup_narrowed_view(
        &self,
        path: &narrowing::ReferencePath,
    ) -> Option<&narrowing::NarrowedView> {
        // `never` narrowings get no shadow local in codegen; fall through to
        // the un-narrowed type rather than naming a binding that has none.
        self.innermost_narrowing(path)
            .filter(|view| !narrowing::is_ruled_out(&view.narrowed_ty))
    }

    /// The literals `path` is already known not to hold, which a further
    /// narrowing of it keeps: `s !== S.X` still holds inside `s !== null`.
    pub(super) fn known_exclusions(
        &self,
        path: &narrowing::ReferencePath,
    ) -> std::collections::BTreeSet<narrowing::LiteralValue> {
        self.lookup_narrowed_view(path)
            .map(|view| view.excluded_literals.clone())
            .unwrap_or_default()
    }

    /// A read of `path` under the narrowing that holds there. A guard that
    /// rules out every value (its view [`narrowing::RULED_OUT`]) reads as `never`, as in
    /// TypeScript, where [`Self::rules_out_to_never`] allows: no value
    /// reaches the read, and codegen emits a trap for it.
    ///
    /// Code that never runs by its syntax (after a `return`, a `throw` or an
    /// endless loop) reads declared types, as in TypeScript, whose binder
    /// gives it no flow. Code after an exhaustive `switch` still narrows: there
    /// TypeScript's flow reaches it.
    pub(super) fn narrowed_read(
        &self,
        path: narrowing::ReferencePath,
    ) -> Option<(crate::TypedExprKind, Type)> {
        if self.declared_read.as_ref() == Some(&path) {
            return None;
        }
        if !self.reachable && !self.unreachable_by_exhaustive_switch {
            return None;
        }
        let view = self.innermost_narrowing(&path)?;
        let narrowed_ty = if !narrowing::is_ruled_out(&view.narrowed_ty) {
            view.narrowed_ty.clone()
        } else if self.reads_as_never(&path) {
            Type::Never
        } else {
            return None;
        };
        let binding = view.binding.clone();
        Some((
            crate::TypedExprKind::LocalNarrowRef { binding, path },
            narrowed_ty,
        ))
    }

    /// Whether `path` reads as `never` because a guard ruled out every value,
    /// as [`Self::narrowed_read`] types a plain read of it.
    pub(super) fn reads_ruled_out_as_never(&self, path: &narrowing::ReferencePath) -> bool {
        self.declared_read.as_ref() != Some(path)
            && self
                .innermost_narrowing(path)
                .is_some_and(|view| narrowing::is_ruled_out(&view.narrowed_ty))
            && self.reads_as_never(path)
    }

    /// Whether a guard that ruled out every value of `path` makes it read as
    /// `never`. A type parameter or `unknown` hides values a guard can't see
    /// ruled out, so `typeof x === "object"` on a `T` is not a contradiction.
    fn reads_as_never(&self, path: &narrowing::ReferencePath) -> bool {
        let declared = if self.is_evolving_path(path) {
            // Auto bindings erase storage, not the type the guard actually tested.
            // Every view's source was inserted into this typed arena at construction.
            self.innermost_narrowing(path)
                .and_then(|view| self.typed_ast.try_expr(view.source).ok())
                .map(|source| source.ty.clone())
        } else {
            self.declared_root_ty(path)
        };
        self.rules_out_to_never(path)
            && declared.is_some_and(|declared| {
                !narrowing::has_erased_member(&declared)
                    && !matches!(declared.peel(), Type::Unknown)
            })
    }

    /// The view the innermost frame holding `path` gives it, unless a frame
    /// in between tombstones it.
    pub(super) fn innermost_narrowing(
        &self,
        path: &narrowing::ReferencePath,
    ) -> Option<&narrowing::NarrowedView> {
        for (frame_idx, frame) in self.narrow_scopes.iter().enumerate().rev() {
            if let Some(view) = frame.get(path) {
                return Some(view);
            }
            if self.tombstone_scopes.get(frame_idx).is_some_and(|tombs| {
                tombs
                    .iter()
                    .any(|(written, reason)| reason.invalidates() && written.is_prefix_of(path))
            }) {
                return None;
            }
        }
        None
    }
}

/// The tombstone in `frame` that kills `path`, if any.
///
/// A write to `o.a` invalidates `o.a.n` as well, so the match is by *prefix*, not
/// by key. Dropping narrowings uses the same prefix rule; asking for an exact key
/// here would let a guard on `o.a.n` survive a write to `o.a` — and the read that
/// followed would return the value the guard saw, not the one that is there.
fn tombstone_covering<'a>(
    frame: &'a std::collections::BTreeMap<narrowing::ReferencePath, narrowing::InvalidationReason>,
    path: &narrowing::ReferencePath,
) -> Option<&'a narrowing::InvalidationReason> {
    frame
        .iter()
        .find(|(key, _)| key.is_prefix_of(path))
        .map(|(_, reason)| reason)
}

/// Whether a key of type `ty` reads a property, as a string does, rather
/// than an element.
fn is_property_key(ty: &Type) -> bool {
    match ty.peel() {
        Type::Union(members) => members.iter().all(is_property_key),
        Type::String | Type::StringLiteral(_) | Type::StringEnum { .. } => true,
        _ => false,
    }
}

pub(super) fn index_literal_value(kind: &crate::TypedExprKind) -> Option<narrowing::LiteralValue> {
    match kind {
        crate::TypedExprKind::Number(n) => Some(narrowing::LiteralValue::Number(
            crate::types::LiteralF64(*n),
        )),
        crate::TypedExprKind::String(s) => Some(narrowing::LiteralValue::String(s.clone())),
        _ => None,
    }
}

fn index_position(kind: &crate::TypedExprKind) -> Option<usize> {
    match kind {
        crate::TypedExprKind::Number(n) if n.is_finite() && n.fract() == 0.0 && *n >= 0.0 => {
            Some(*n as usize)
        }
        _ => None,
    }
}

fn comparison_literal(
    ast: &crate::TypedAst,
    id: ExprId,
) -> Result<Option<narrowing::LiteralValue>, crate::compiler_error::CompilerFailure> {
    let expr = ast
        .try_expr(id)
        .map_err(crate::typechecker::arena_failure)?;
    if let Some(value) = enum_member_literal(&expr.kind) {
        return Ok(Some(value));
    }
    literal_value_of(&expr.kind).map_or_else(
        || {
            Ok::<_, crate::compiler_error::CompilerFailure>({
                match super::expr::literal_comparison_type(ast, expr)? {
                    Type::NumberLiteral(value) => Some(narrowing::LiteralValue::Number(value)),
                    Type::StringLiteral(value) => Some(narrowing::LiteralValue::String(value)),
                    Type::BooleanLiteral(value) => Some(narrowing::LiteralValue::Boolean(value)),
                    _ => None,
                }
            })
        },
        |value| Ok(Some(value)),
    )
}

/// The value an enum member reference holds, which is what comparing with
/// it tests, as a `case` label with it does.
fn enum_member_literal(kind: &crate::TypedExprKind) -> Option<narrowing::LiteralValue> {
    match kind {
        crate::TypedExprKind::NumberEnumMember { value, .. } => Some(
            narrowing::LiteralValue::Number(crate::types::LiteralF64(*value)),
        ),
        crate::TypedExprKind::StringEnumMember { value, .. } => {
            Some(narrowing::LiteralValue::String(value.clone()))
        }
        _ => None,
    }
}

/// Whether the operand is a literal written in the source, not a reference
/// whose type is a literal.
fn is_written_literal(
    ast: &crate::TypedAst,
    id: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let expr = ast
        .try_expr(id)
        .map_err(crate::typechecker::arena_failure)?;
    Ok(literal_value_of(&expr.kind).is_some())
}

/// The literals an operand's type allows, when it is a union of two or more
/// literals and nothing else.
fn comparison_literal_union(
    ast: &crate::TypedAst,
    id: ExprId,
) -> Result<Option<Vec<(narrowing::LiteralValue, Type)>>, crate::compiler_error::CompilerFailure> {
    let expr = ast
        .try_expr(id)
        .map_err(crate::typechecker::arena_failure)?;
    let Type::Union(members) = expr.ty.peel() else {
        return Ok(None);
    };
    Ok(members
        .iter()
        .map(|member| {
            narrowing::unit_literal_value(member)
                .map(|literal| (literal.clone(), compared_literal_type(member, &literal)))
        })
        .collect())
}

/// The type a path compared with `literal`, a value of type `ty`, narrows
/// to where nothing narrower holds it: the enum member type `E.A` for a
/// member, and the literal's own type otherwise.
fn compared_literal_type(ty: &Type, literal: &narrowing::LiteralValue) -> Type {
    if ty.enum_member_value().is_some() {
        ty.peel().clone()
    } else {
        literal_to_type(literal)
    }
}

/// Joins the two ways a short-circuit condition can reach one outcome, one
/// path at a time, as TypeScript does: a path holds what either way leaves in
/// it, and a way that narrows it to nothing adds nothing. In `typeof x ===
/// "string" || typeof x === "string"` the right side never holds, and the true
/// branch keeps `x: string`. A way that can't happen because of one path
/// still counts for the others: in `s || x` with `s: ""` and `x: 0`, the true
/// branch reads `s` as `""`, not `never`.
fn join_condition_envs(
    left: narrowing::NarrowEnv,
    right: narrowing::NarrowEnv,
) -> narrowing::NarrowEnv {
    narrowing::union_envs(left, Default::default(), right, Default::default()).0
}

fn is_unreachable_env(env: &narrowing::NarrowEnv) -> bool {
    env.values().any(|view| {
        let ty = view.narrowed_ty.peel();
        matches!(ty, Type::Never) || narrowing::is_ruled_out(ty)
    })
}

/// Whether a property both shapes require holds unit values in each and
/// none in common, as `kind: "a"` and `kind: "b"` do.
fn have_disjoint_unit_property(
    left: &std::collections::BTreeMap<String, crate::types::ObjectField>,
    right: &std::collections::BTreeMap<String, crate::types::ObjectField>,
) -> bool {
    left.iter().any(|(key, left_field)| {
        let Some(right_field) = right.get(key) else {
            return false;
        };
        if left_field.optional || right_field.optional {
            return false;
        }
        let (Some(left_values), Some(right_values)) = (
            unit_values(&left_field.read_ty()),
            unit_values(&right_field.read_ty()),
        ) else {
            return false;
        };
        left_values.is_disjoint(&right_values)
    })
}

/// The values a type made only of literals, `null` and `undefined` holds, or
/// `None` if it has another member.
fn unit_values(ty: &Type) -> Option<std::collections::BTreeSet<narrowing::LiteralValue>> {
    narrowing::union_members(ty)
        .into_iter()
        .map(|member| match member.peel() {
            Type::Boolean => None,
            other => narrowing::unit_value(other),
        })
        .collect()
}

/// Whether one object can have both types though neither is assignable to the
/// other: structural types overlap (`{ a: number }` and `{ b: number }` both
/// hold `{ a: 1, b: 2 }`). Two classes can't, since an instance has one class
/// and assignability already covers a subclass.
fn may_share_an_object(left: &Type, right: &Type) -> bool {
    let is_non_primitive = |ty: &Type| {
        !matches!(
            ty.peel(),
            Type::Null
                | Type::Undefined
                | Type::String
                | Type::StringLiteral(_)
                | Type::Number
                | Type::NumberLiteral(_)
                | Type::Boolean
                | Type::BooleanLiteral(_)
                | Type::BigInt
                | Type::BigIntLiteral(_)
        )
    };
    let is_class = |ty: &Type| matches!(ty.peel(), Type::ClassRef { .. });
    is_non_primitive(left) && is_non_primitive(right) && !(is_class(left) && is_class(right))
}

/// Adds the views of `extra` on paths `env` doesn't narrow.
fn add_missing_views(env: &mut narrowing::NarrowEnv, extra: narrowing::NarrowEnv) {
    for (path, view) in extra.into_iter() {
        if !env.contains_key(&path) {
            env.insert(path, view);
        }
    }
}

/// Each tuple member's element type at `position`, when that position is a
/// discriminant: the members type it differently, some with a unit type such
/// as `null`, as [`Inferer::discriminant_field_types`] requires of a field.
pub(super) fn discriminant_element_types(
    members: &[Type],
    position: usize,
) -> Option<Vec<Option<Type>>> {
    let element_tys: Vec<Type> = members
        .iter()
        .map(|member| tuple_element_read_ty(member, position))
        .collect::<Option<_>>()?;
    if element_tys.iter().any(narrowing::has_type_parameter_member) {
        return None;
    }
    let is_uniform = element_tys.iter().all(|ty| Some(ty) == element_tys.first());
    (element_tys.iter().any(narrowing::has_unit_member) && !is_uniform)
        .then(|| element_tys.into_iter().map(Some).collect())
}

/// What a discriminant read tests the object it reads from by.
enum DiscriminantKey {
    Field(String),
    Position(usize),
}

/// The object a discriminant read tests: its path, declared type, span, a
/// source that reads it, and the key the read takes.
struct DiscriminantRoot {
    path: narrowing::ReferencePath,
    ty: Type,
    span: Span,
    kind: crate::TypedExprKind,
    key: DiscriminantKey,
    /// `kind` is the receiver as read, which a narrowing must replace with
    /// one that bypasses the receiver's own narrowed views.
    read_unnarrowed: bool,
}

/// `compared` with the type parameters among `ty`'s members, which equality
/// with `null` or `undefined` leaves as they were, as in TypeScript: a `T`
/// may hold either.
fn with_type_parameters_of(ty: &Type, compared: Type) -> Type {
    let members = match ty.peel() {
        Type::Union(members) => members.as_slice(),
        _ => std::slice::from_ref(ty),
    };
    let mut kept: Vec<Type> = members
        .iter()
        .filter(|member| matches!(member.peel(), Type::GenericParam { .. }))
        .cloned()
        .collect();
    if kept.is_empty() {
        return compared;
    }
    kept.push(compared);
    Type::union(kept)
}

/// What an `unknown` equal to a value of type `value_ty` holds, as TypeScript
/// narrows it: a primitive (an enum included) or `object` value's own type,
/// and `object` for any other object type. A union says too little to narrow
/// by, and an object type a primitive is assignable to (`{}`, or an interface
/// whose members a string has) holds no object for certain, so both stay
/// `unknown`.
fn unknown_equal_to(value_ty: &Type, types: super::assignable::TypeResolver) -> Type {
    match value_ty.peel() {
        Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::NonPrimitive => value_ty.clone(),
        Type::NumberEnum { .. } | Type::StringEnum { .. } => value_ty.clone(),
        _ if [Type::String, Type::Number, Type::Boolean, Type::BigInt]
            .iter()
            .any(|primitive| super::assignable::assignable(primitive, value_ty, types)) =>
        {
            Type::Unknown
        }
        Type::Object { .. }
        | Type::Array(_)
        | Type::Tuple(_)
        | Type::Function { .. }
        | Type::InterfaceRef { .. }
        | Type::ClassRef { .. }
        | Type::Uint8Array => Type::NonPrimitive,
        _ => Type::Unknown,
    }
}

/// Whether every value of `ty` other than `null` and `undefined` has fields,
/// so that a property read of it is a field path.
fn reads_fields(ty: &Type) -> bool {
    narrowing::union_members(&narrowing::strip_nullish(ty))
        .into_iter()
        .all(Inferer::is_field_bearing)
}

/// What a tuple `member` reads at `position`: its element, with `undefined`
/// when the element is optional, and `undefined` past its end, as a pattern
/// reads it.
fn tuple_element_read_ty(member: &Type, position: usize) -> Option<Type> {
    let Type::Tuple(elements) = member.peel() else {
        return None;
    };
    Some(
        elements
            .element_at(position)
            .map_or(Type::Undefined, |element| {
                crate::ObjectField::widen_optional(position >= elements.required_len(), element)
            }),
    )
}

/// How an assertion call names its target.
enum AssertionTarget {
    Declared,
    /// A name whose type at the call is not one it was declared with.
    Inferred,
    /// Not a name or a member of one: `checks[0](v)`.
    NotAName,
}
