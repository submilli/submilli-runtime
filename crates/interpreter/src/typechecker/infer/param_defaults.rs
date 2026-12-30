//! Parameter defaults run in the callee, before its body and in source order.

use super::diagnostics::with_fact;
use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;
use crate::{ExprId, ParamDecl, Span, StmtId, Type, TypedExprKind, TypedStmt, TypedStmtKind};

use super::literal_freshness::LiteralOrigin;
use super::{Inferer, arena_failure};

#[derive(Clone, Copy)]
pub(super) enum TrialMode {
    ParameterType,
    ClosureDefault {
        span: Span,
        immediately_invoked: bool,
    },
    Expression,
}

impl Inferer<'_> {
    /// Bind parameters and lower defaults to assignments to their incoming slots.
    /// Reads coerce from ABI storage to the initialized binding's type.
    /// Call after pushing the parameter scope and before inferring the body.
    pub(super) fn infer_parameter_defaults(
        &mut self,
        params: &[ParamDecl],
        input_types: &[Type],
    ) -> Result<Vec<StmtId>, CompilerFailure> {
        self.infer_parameter_defaults_with_inferred(
            params,
            input_types,
            &[],
            TrialMode::ParameterType,
        )
    }

    /// Like [`Self::infer_parameter_defaults`], with `inferred_from_default[i]`
    /// marking parameters whose authored type `infer_arrow` already inferred
    /// from `params[i].default`. Inside a parameter-type trial those defaults
    /// are not re-lowered so nested unannotated defaults stay bounded.
    pub(super) fn infer_parameter_defaults_with_inferred(
        &mut self,
        params: &[ParamDecl],
        input_types: &[Type],
        inferred_from_default: &[bool],
        trial_mode: TrialMode,
    ) -> Result<Vec<StmtId>, CompilerFailure> {
        if params.len() != input_types.len() {
            return Err(super::inference_failure(
                "parameter/input type length mismatch",
            ));
        }
        // All parameters share their incoming slots, including references from
        // closures created by an earlier default. Lexical analysis rejects reads
        // before initialization while permitting deferred closure reads.
        for (param, input_ty) in params.iter().zip(input_types) {
            let write_ty = self.parameter_write_type(param, input_ty)?;
            let body_ty = if param.default.is_some() {
                without_undefined(input_ty)
            } else {
                input_ty.clone()
            };
            self.bind_initialized_parameter(param, input_ty, body_ty, write_ty);
        }
        // Without defaults or patterns no code runs before the body, so every
        // parameter is initialized on entry and needs no prologue.
        if !params.iter().any(|param| {
            param.default.is_some() || self.ast.parameter_bindings.contains_key(&param.name.span)
        }) {
            for (param, input_ty) in params.iter().zip(input_types) {
                self.record_authored_parameter_type(param.name.span, input_ty);
            }
            return Ok(Vec::new());
        }
        self.predeclare_parameter_destructuring(params, trial_mode)?;
        if !self.prebinding_parameter_types && params.iter().any(|param| param.default.is_some()) {
            // A default may name any parameter, so every one is declared with
            // its initialized type first. That changes what pattern bindings
            // decompose, so they are predeclared again on top of it.
            self.predeclare_initialized_parameters(params, input_types, trial_mode)?;
            self.predeclare_parameter_destructuring(params, trial_mode)?;
        }
        let mut prologue = Vec::new();
        let mut earlier_narrowed = false;
        for (index, (param, input_ty)) in params.iter().zip(input_types).enumerate() {
            if let Some(default) = param.default {
                let write_ty = self.parameter_write_type(param, input_ty)?;
                // An earlier `T | undefined` default narrows out `undefined`
                // when lowered, so a later unannotated default whose probed
                // `write_ty` still admits `undefined` must re-lower to pick up
                // the narrowed read type.
                let skip_in_trial = self.prebinding_parameter_types
                    && inferred_from_default.get(index).copied().unwrap_or(false)
                    && !(earlier_narrowed && without_undefined(&write_ty) != write_ty);
                if skip_in_trial {
                    // Inside a parameter-type trial, `infer_arrow` already
                    // inferred `default` into the parameter's authored type;
                    // avoid re-inferring nested unannotated defaults so trial
                    // work stays bounded.
                    self.bind_initialized_parameter(param, input_ty, write_ty.clone(), write_ty);
                } else {
                    let reads_before = self.parameter_read_types(params);
                    let written = self.lower_default_capturing_writes(
                        param,
                        input_ty,
                        default,
                        &mut prologue,
                    )?;
                    self.join_default_writes(params, param, reads_before, &written);
                    if without_undefined(&write_ty) != write_ty {
                        earlier_narrowed = true;
                    }
                }
            } else {
                let incoming = self.parameter_input(param, input_ty)?;
                prologue.push(self.initialize_parameter(param, input_ty, incoming)?);
                self.record_authored_parameter_type(param.name.span, input_ty);
            }
            self.infer_parameter_destructuring(param, &mut prologue)?;
        }
        Ok(prologue)
    }

    /// Initialize `param` from its default when the incoming value is
    /// `undefined`, and from the incoming value otherwise.
    fn lower_parameter_default(
        &mut self,
        param: &ParamDecl,
        input_ty: &Type,
        default: ExprId,
        prologue: &mut Vec<StmtId>,
    ) -> Result<(), CompilerFailure> {
        let span = param.name.span;
        let target = without_undefined(input_ty);
        let declared = if let Some(annotation) = &param.ty {
            self.resolve_type(annotation)?
        } else {
            input_ty.clone()
        };
        // An unannotated parameter's type is its default's own, which an object
        // pattern shapes; typing the default against it again would lose that.
        // One typed from its argument is the default's context instead.
        let shaped_by_pattern = param.ty.is_none()
            && !self
                .parameters_typed_by_arguments
                .contains(&param.name.span)
            && self
                .ast
                .object_pattern_sources
                .contains_key(&super::expr::peel_parens(self.ast, default)?);
        let expected = (!shaped_by_pattern).then_some(&declared);
        let errors_before = self.error_count();
        let (default_value, default_ty) = self.infer_expr(default, expected)?;
        // A parameter whose type names `undefined` takes a missing default,
        // and reads as maybe `undefined`.
        // Only a written type that names `undefined` takes a missing default:
        // an unannotated parameter's type admits `undefined` because the
        // argument may be omitted, and its default then reads the value.
        let default_ty = if param.ty.is_some() {
            self.absorb_into_declared(expected, default_value, default_ty)?
        } else {
            default_ty
        };
        let default_span = self.ast.try_expr(default).map_err(arena_failure)?.span;
        // Replace only the outer contextual mismatch with the parameter
        // diagnostic; keep errors from inside the initializer intact.
        self.drop_contextual_mismatch(default_span, &declared, &default_ty);
        // A parameter typed from its argument is typed as an annotated one is:
        // a default that doesn't fit was reported against it, once, and the
        // body sees the parameter's type.
        let typed_by_argument = self.parameters_typed_by_arguments.contains(&span);
        if !typed_by_argument || self.error_count() == errors_before {
            self.check_parameter_default(param, &declared, &default_ty, default_span);
        }
        if param.ty.is_none()
            && super::expr::type_contains_error(&declared)
            && self.error_count() == errors_before
        {
            self.error_with_help(
                span,
                format!(
                    "cannot infer type of parameter `{}` from its default value",
                    param.name.name
                ),
                vec![format!(
                    "add an explicit type annotation to parameter `{}`",
                    param.name.name
                )],
            );
        }
        let body_ty = if typed_by_argument {
            target.clone()
        } else {
            self.initialized_parameter_type(input_ty, &default_ty)
        };
        let write_ty = self.parameter_write_type(param, input_ty)?;
        self.record_authored_parameter_type(span, &write_ty);
        let incoming = self.parameter_input(param, input_ty)?;
        let undefined =
            self.push_synthetic_expr(TypedExprKind::Undefined, Type::Undefined, span)?;
        let condition = self.push_synthetic_expr(
            TypedExprKind::Binary {
                op: crate::ast::BinOp::Eq,
                lhs: incoming,
                rhs: undefined,
            },
            Type::Boolean,
            span,
        )?;
        let present = if matches!(target.peel(), Type::Never) {
            undefined
        } else {
            self.push_synthetic_expr(
                TypedExprKind::Cast {
                    value: incoming,
                    target_ty: target.clone(),
                    check: None,
                },
                target,
                span,
            )?
        };
        let value = self.push_synthetic_expr(
            TypedExprKind::Ternary {
                cond: condition,
                then_: default_value,
                else_: present,
            },
            body_ty.clone(),
            span,
        )?;
        prologue.push(self.initialize_parameter(param, input_ty, value)?);
        self.bind_initialized_parameter(param, input_ty, body_ty, write_ty);
        Ok(())
    }

    /// Lowers `param`'s default in a narrowing frame of its own and returns
    /// what that frame left: the narrowings its writes installed, which must
    /// not leak into the body, since the default may not run.
    fn lower_default_capturing_writes(
        &mut self,
        param: &ParamDecl,
        input_ty: &Type,
        default: ExprId,
        prologue: &mut Vec<StmtId>,
    ) -> Result<super::narrowing::NarrowEnv, CompilerFailure> {
        self.push_narrow_frame(super::narrowing::NarrowEnv::new());
        let lowered = self.lower_parameter_default(param, input_ty, default, prologue);
        // The frame comes off before an error propagates, to keep the stack
        // balanced.
        let (written, _) = self.pop_narrow_frame_capture()?;
        lowered?;
        Ok(written)
    }

    fn parameter_read_types(&self, params: &[ParamDecl]) -> Vec<Option<Type>> {
        params
            .iter()
            .map(|param| {
                self.scopes
                    .get(&param.name.name)
                    .map(|entry| entry.ty.clone())
            })
            .collect()
    }

    /// A default that writes an earlier parameter resets its read to the
    /// declared type. The default may not run, so the read joins what it was
    /// before with what the default left (`written`), as tsc's flow does.
    fn join_default_writes(
        &mut self,
        params: &[ParamDecl],
        defaulted: &ParamDecl,
        reads_before: Vec<Option<Type>>,
        written: &super::narrowing::NarrowEnv,
    ) {
        for (param, before) in params.iter().zip(reads_before) {
            let name = &param.name.name;
            if name == &defaulted.name.name {
                continue;
            }
            let (Some(before), Some(entry)) = (before, self.scopes.get(name)) else {
                continue;
            };
            if entry.ty == before {
                continue;
            }
            let path = super::narrowing::ReferencePath::root(super::narrowing::BindingId::Local {
                name: name.clone(),
                decl_scope: entry.decl_scope,
            });
            let after = written
                .get(&path)
                .map_or_else(|| entry.ty.clone(), |view| view.narrowed_ty.clone());
            self.scopes
                .set_parameter_read_type(name, Type::union(vec![before, after]));
        }
    }

    fn parameter_write_type(
        &mut self,
        param: &ParamDecl,
        input_ty: &Type,
    ) -> Result<Type, CompilerFailure> {
        if param.default.is_none() {
            return Ok(input_ty.clone());
        }
        if let Some(annotation) = &param.ty {
            return self.resolve_type(annotation);
        }
        let span = param.name.span;
        let source_ty = self
            .typed_ast
            .authored_parameter_types
            .get(&(span.file.0, span.start, span.end))
            .ok_or_else(|| {
                super::inference_failure("missing inferred parameter source type").with_span(span)
            })?;
        self.apply_body_instantiations(source_ty)
            .map_err(super::type_limit_at(span))
    }

    fn initialized_parameter_type(&self, input_ty: &Type, default_ty: &Type) -> Type {
        let present = without_undefined(input_ty);
        if super::assignable::assignable(default_ty, &present, self.resolver()) {
            present
        } else {
            Type::union(vec![present, default_ty.widen_literal()])
        }
    }

    fn bind_initialized_parameter(
        &mut self,
        param: &ParamDecl,
        input_ty: &Type,
        body_ty: Type,
        write_ty: Type,
    ) {
        let write_ty = self.local_storage_ty(&param.name, write_ty);
        let read_ty = if self
            .captured_mutators
            .contains(&(param.name.name.clone(), param.name.span))
        {
            write_ty.clone()
        } else {
            self.local_storage_ty(&param.name, body_ty)
        };
        // An annotated parameter's literal types are regular. One typed only by
        // the expected function type takes whatever literals that type was
        // inferred with, so its literal types count as fresh.
        let literal_origin = if param.ty.is_some() {
            LiteralOrigin::Declared
        } else {
            LiteralOrigin::Unknown
        };
        self.scopes.insert_parameter(
            param.name.name.clone(),
            read_ty,
            input_ty.clone(),
            param.name.span,
            literal_origin,
        );
        self.scopes
            .set_parameter_declared_type(&param.name.name, write_ty);
    }

    /// Defaults can create closures that read later parameters. Discover their
    /// initialized types before inferring those closure bodies; source input
    /// types include omission and do not describe the initialized reads.
    fn predeclare_initialized_parameters(
        &mut self,
        params: &[ParamDecl],
        input_types: &[Type],
        trial_mode: TrialMode,
    ) -> Result<(), CompilerFailure> {
        let types = self.with_trial(trial_mode, |this| {
            this.initialized_parameter_types(params, input_types)
        })?;
        for ((param, input_ty), (mut body_ty, write_ty)) in
            params.iter().zip(input_types).zip(types)
        {
            // An earlier default's closure can run after a body assignment.
            // The ordered pass restores the initial read refinement for the
            // parameter's own body until that assignment executes.
            if self.last_assignments.contains_key(&param.name.span) {
                body_ty = write_ty.clone();
            }
            self.bind_initialized_parameter(param, input_ty, body_ty, write_ty);
        }
        Ok(())
    }

    fn initialized_parameter_types(
        &mut self,
        params: &[ParamDecl],
        input_types: &[Type],
    ) -> Result<Vec<(Type, Type)>, CompilerFailure> {
        let mut types = Vec::with_capacity(params.len());
        for (param, input_ty) in params.iter().zip(input_types) {
            let write_ty = self.parameter_write_type(param, input_ty)?;
            let body_ty = if let Some(default) = param.default {
                let kind = &self.ast.try_expr(default).map_err(arena_failure)?.kind;
                if matches!(
                    kind,
                    crate::ExprKind::Arrow { .. } | crate::ExprKind::FunctionExpression { .. }
                ) {
                    // Constructing a function always yields a defined value;
                    // its body is checked once all sibling types are ready.
                    without_undefined(input_ty)
                } else {
                    let (_, default_ty) = self.infer_expr(default, Some(&write_ty))?;
                    self.initialized_parameter_type(input_ty, &default_ty)
                }
            } else {
                input_ty.clone()
            };
            self.bind_initialized_parameter(param, input_ty, body_ty.clone(), write_ty.clone());
            self.infer_parameter_destructuring(param, &mut Vec::new())?;
            types.push((body_ty, write_ty));
        }
        Ok(types)
    }

    /// Pre-seed every parameter name and destructured parameter binding name in
    /// `params` as `Type::Error` so forward default probes shadow outer
    /// bindings of the same name instead of leaking them.
    pub(super) fn preseed_parameter_names(
        &mut self,
        params: &[ParamDecl],
    ) -> Result<(), CompilerFailure> {
        for param in params {
            self.scopes
                .insert(param.name.name.clone(), Type::Error, false, param.name.span);
            let Some(statements) = self.ast.parameter_bindings.get(&param.name.span).cloned()
            else {
                continue;
            };
            for statement in statements {
                let (name, is_const) =
                    match &self.ast.try_stmt(statement).map_err(arena_failure)?.kind {
                        crate::StmtKind::Let { name, .. } => (name.clone(), false),
                        crate::StmtKind::Const { name, .. } => (name.clone(), true),
                        crate::StmtKind::ObjectRest { name, is_const, .. } => {
                            (name.clone(), *is_const)
                        }
                        _ => continue,
                    };
                self.scopes
                    .insert(name.name, Type::Error, is_const, name.span);
            }
        }
        Ok(())
    }

    /// Discover later pattern bindings before an earlier default closure reads
    /// them. The trial has no runtime roots; the ordered pass below remains the
    /// sole source of initialization statements and user-facing diagnostics.
    pub(super) fn predeclare_parameter_destructuring(
        &mut self,
        params: &[ParamDecl],
        mode: TrialMode,
    ) -> Result<(), CompilerFailure> {
        let statements = params
            .iter()
            .filter_map(|param| self.ast.parameter_bindings.get(&param.name.span))
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        if statements.is_empty() {
            return Ok(());
        }
        let bindings =
            self.with_trial(mode, |this| this.infer_parameter_binding_types(&statements))?;
        for (name, ty, is_const) in bindings {
            self.scopes.insert(name.name, ty, is_const, name.span);
        }
        Ok(())
    }

    /// Keep speculative flow and parameter metadata out of the ordered pass.
    /// Arena work and type-budget charges remain accounted for; nested trials
    /// are disabled so nested default expressions do not multiply the work.
    /// The trial sees no narrowing: a parameter is typed at its function's
    /// start.
    pub(super) fn with_parameter_type_trial<T>(
        &mut self,
        infer: impl FnOnce(&mut Self) -> Result<T, CompilerFailure>,
    ) -> Result<T, CompilerFailure> {
        self.with_trial(TrialMode::ParameterType, infer)
    }

    /// [`Self::with_parameter_type_trial`] for an arrow/closure parameter
    /// default: applies the closure's narrowing boundary so `const`-rooted and
    /// immediately-invoked narrowings remain visible to the default.
    pub(super) fn with_closure_default_trial<T>(
        &mut self,
        span: Span,
        immediately_invoked: bool,
        infer: impl FnOnce(&mut Self) -> Result<T, CompilerFailure>,
    ) -> Result<T, CompilerFailure> {
        self.with_trial(
            TrialMode::ClosureDefault {
                span,
                immediately_invoked,
            },
            infer,
        )
    }

    /// Speculative trial for an expression or overload candidate inferred ahead
    /// of where it stands: sees active narrowing and leaves parameter-prebinding
    /// mode unchanged so overload selection runs full default checking.
    pub(super) fn with_expression_trial<T>(
        &mut self,
        infer: impl FnOnce(&mut Self) -> Result<T, CompilerFailure>,
    ) -> Result<T, CompilerFailure> {
        self.with_trial(TrialMode::Expression, infer)
    }

    pub(super) fn with_trial<T>(
        &mut self,
        mode: TrialMode,
        infer: impl FnOnce(&mut Self) -> Result<T, CompilerFailure>,
    ) -> Result<T, CompilerFailure> {
        let scopes = self.scopes.clone();
        let reachable = self.reachable;
        let diagnostics = self.diagnostics.len();
        let pattern_sources = self.pattern_sources.clone();
        let last_write_spans = self.last_write_spans.clone();
        let nested_functions = self.nested_functions.clone();
        let read_before_super = self.read_before_super;
        let super_seen = self.super_seen;
        let cast_operand = self.cast_operand.take();
        let immediately_invoked = self.immediately_invoked.take();
        let invoked_return_hint = self.invoked_return_hint.take();
        let invoked_parameter_types = self.invoked_parameter_types.take();
        let invoked_argument_memo = self.invoked_argument_memo.take();
        let pre_inferred_default_params = self.pre_inferred_default_params.take();
        let inputs = self.typed_ast.parameter_inputs.clone();
        let initializations = self.typed_ast.parameter_initializations.clone();
        let prologues = self.typed_ast.parameter_default_prologues.clone();
        let authored_types = self.typed_ast.authored_parameter_types.clone();
        let rest_packed_calls = self.typed_ast.rest_packed_calls.clone();
        let (flow, prebinding) = match mode {
            TrialMode::Expression => (Some(self.copy_narrowing()), false),
            TrialMode::ParameterType => {
                self.enter_function_declaration_narrow_boundary();
                (None, true)
            }
            TrialMode::ClosureDefault {
                span,
                immediately_invoked,
            } => {
                let _seed = self.enter_closure_narrow_boundary(span, immediately_invoked)?;
                (None, true)
            }
        };
        let was_prebinding = self.prebinding_parameter_types;
        if prebinding {
            self.prebinding_parameter_types = true;
        }
        let result = infer(self);
        self.prebinding_parameter_types = was_prebinding;
        let restored = match flow {
            Some(saved) => {
                self.restore_narrowing(saved);
                Ok(())
            }
            None => self.exit_closure_narrow_boundary(),
        };
        self.scopes.restore(scopes);
        self.reachable = reachable;
        self.pattern_sources = pattern_sources;
        self.last_write_spans = last_write_spans;
        self.nested_functions = nested_functions;
        self.read_before_super = read_before_super;
        self.super_seen = super_seen;
        self.cast_operand = cast_operand;
        self.immediately_invoked = immediately_invoked;
        self.invoked_return_hint = invoked_return_hint;
        self.invoked_parameter_types = invoked_parameter_types;
        self.invoked_argument_memo = invoked_argument_memo;
        self.pre_inferred_default_params = pre_inferred_default_params;
        self.typed_ast.parameter_inputs = inputs;
        self.typed_ast.parameter_initializations = initializations;
        self.typed_ast.parameter_default_prologues = prologues;
        self.typed_ast.authored_parameter_types = authored_types;
        self.typed_ast.rest_packed_calls = rest_packed_calls;
        let types = result?;
        restored?;
        self.diagnostics.truncate(diagnostics);
        Ok(types)
    }

    fn infer_parameter_binding_types(
        &mut self,
        statements: &[StmtId],
    ) -> Result<Vec<(crate::Ident, Type, bool)>, CompilerFailure> {
        let mut bindings = Vec::new();
        for &statement in statements {
            let (name, is_const) = match &self.ast.try_stmt(statement).map_err(arena_failure)?.kind
            {
                crate::StmtKind::Let { name, .. } => (name.clone(), false),
                crate::StmtKind::Const { name, .. } => (name.clone(), true),
                crate::StmtKind::ObjectRest { name, is_const, .. } => (name.clone(), *is_const),
                _ => {
                    return Err(super::inference_failure(
                        "parameter decomposition is not a binding",
                    ));
                }
            };
            self.infer_parameter_binding_stmt(statement)?;
            let ty = self
                .scopes
                .get(&name.name)
                .ok_or_else(|| {
                    super::inference_failure("parameter pattern binding was not inferred")
                        .with_span(name.span)
                })?
                .ty
                .clone();
            bindings.push((name, ty, is_const));
        }
        Ok(bindings)
    }

    fn parameter_input(&mut self, param: &ParamDecl, ty: &Type) -> Result<ExprId, CompilerFailure> {
        let id = self.push_synthetic_expr(
            TypedExprKind::LocalRef {
                ident: param.name.clone(),
                boxed: false,
            },
            ty.clone(),
            param.name.span,
        )?;
        self.typed_ast.parameter_inputs.insert(id);
        Ok(id)
    }

    fn initialize_parameter(
        &mut self,
        param: &ParamDecl,
        storage_ty: &Type,
        value: ExprId,
    ) -> Result<StmtId, CompilerFailure> {
        let statement = self
            .typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::AssignLocal {
                    ident: param.name.clone(),
                    target_ty: storage_ty.clone(),
                    value,
                    boxed: false,
                    narrowed_shadow_ty: None,
                },
                span: param.name.span,
            })
            .map_err(arena_failure)?;
        self.typed_ast.parameter_initializations.insert(statement);
        Ok(statement)
    }

    pub(super) fn record_authored_parameter_type(&mut self, span: Span, ty: &Type) {
        self.typed_ast.authored_parameter_types.insert(
            (span.file.0, span.start, span.end),
            super::generic::erase_generic_params(ty),
        );
    }

    fn check_parameter_default(
        &mut self,
        param: &ParamDecl,
        declared: &Type,
        default_ty: &Type,
        span: Span,
    ) {
        if super::assignable::assignable(default_ty, declared, self.resolver()) {
            return;
        }
        let Some(concrete) = super::signatures::without_type_vars(declared) else {
            self.error_with_help(span, ts::type_not_assignable(default_ty, declared), vec![format!(
                "parameter `{}` cannot have a default value: its type `{declared}` is chosen by the caller", param.name.name,
            ), "use a value of the same type parameter, or a type independent of the caller's \
                choice".into()]);
            return;
        };
        let help = if concrete == *declared {
            Vec::new()
        } else {
            vec![format!(
                "the caller picks what a type parameter stands for, so the default has to fit `{concrete}` — the rest of `{declared}`"
            )]
        };
        self.error_with_help(
            span,
            self.mismatch_message(
                super::mismatch::MismatchSite::Assignment,
                declared,
                default_ty,
            ),
            with_fact(
                format!(
                    "this is the default value of parameter `{}`",
                    param.name.name
                ),
                help,
            ),
        );
    }

    pub(super) fn infer_parameter_destructuring(
        &mut self,
        param: &ParamDecl,
        prologue: &mut Vec<StmtId>,
    ) -> Result<(), CompilerFailure> {
        let statements = self
            .ast
            .parameter_bindings
            .get(&param.name.span)
            .cloned()
            .unwrap_or_default();
        for statement in statements {
            if let Some(statement) = self.infer_parameter_binding_stmt(statement)? {
                self.typed_ast.parameter_initializations.insert(statement);
                prologue.push(statement);
            }
        }
        Ok(())
    }

    pub(super) fn prepend_parameter_defaults(
        &mut self,
        mut prologue: Vec<StmtId>,
        body: StmtId,
    ) -> Result<StmtId, CompilerFailure> {
        if prologue.is_empty() {
            return Ok(body);
        }
        let span = self.typed_ast.try_stmt(body).map_err(arena_failure)?.span;
        let count = prologue.len();
        prologue.push(body);
        let wrapped = self
            .typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Block(prologue),
                span,
            })
            .map_err(arena_failure)?;
        self.typed_ast
            .parameter_default_prologues
            .insert(wrapped, count);
        Ok(wrapped)
    }

    pub(super) fn local_storage_read(
        &mut self,
        ident: crate::Ident,
        storage_ty: &Type,
        read_ty: &Type,
    ) -> Result<TypedExprKind, CompilerFailure> {
        let kind = TypedExprKind::LocalRef {
            ident: ident.clone(),
            boxed: false,
        };
        if storage_ty == read_ty {
            return Ok(kind);
        }
        let value = self.push_synthetic_expr(kind, storage_ty.clone(), ident.span)?;
        Ok(TypedExprKind::Cast {
            value,
            target_ty: read_ty.clone(),
            check: None,
        })
    }
}

/// `ty` less `undefined`: the type a parameter has once its default ran, or a
/// spread adds for an optional field. `strip_undefined`, except that
/// `undefined` alone leaves `never` rather than the stripper's poisoned `Error`.
pub(super) fn without_undefined(ty: &Type) -> Type {
    if matches!(ty.peel(), Type::Undefined) {
        return Type::Never;
    }
    super::narrowing::strip_undefined(ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialized_parameter_reads_distinguish_source_and_omission() {
        for default in ["definiteValue()", "optionalValue()"] {
            let result = if default == "definiteValue()" {
                "number"
            } else {
                "number | undefined"
            };
            let expected = if default == "definiteValue()" {
                Type::Number
            } else {
                Type::union(vec![Type::Number, Type::Undefined])
            };
            for kind in ["inferred", "annotated", "contextual"] {
                for form in ["declaration", "arrow", "expression"] {
                    if kind == "contextual" && form == "declaration" {
                        continue;
                    }
                    let callback = if kind == "contextual" {
                        String::new()
                    } else {
                        format!(": () => {result}")
                    };
                    let annotation = if kind == "annotated" {
                        ": number | undefined"
                    } else {
                        ""
                    };
                    let params = format!(
                        "first{callback} = () => read(), read{callback} = () => value, value{annotation} = {default}"
                    );
                    let context = if kind == "contextual" {
                        format!(
                            ": (first?: () => {result}, read?: () => {result}, value?: number) => {result}"
                        )
                    } else {
                        String::new()
                    };
                    let function = match form {
                        "declaration" => {
                            format!("function example({params}): {result} {{ return first(); }}")
                        }
                        "arrow" => format!("const example{context} = ({params}) => first();"),
                        _ => format!(
                            "const example{context} = function({params}) {{ return first(); }};"
                        ),
                    };
                    let source = format!(
                        "function definiteValue(): number {{ return 7; }} function optionalValue(): number | undefined {{ return undefined; }} {function}"
                    );
                    let (typed, diagnostics) = super::super::test_support::run(&source);
                    assert!(
                        diagnostics.is_empty(),
                        "{kind}/{form}/{default}: {diagnostics:?}"
                    );
                    let reads = typed
                        .expr_ids()
                        .unwrap()
                        .filter_map(|id| match &typed.try_expr(id).unwrap().kind {
                            TypedExprKind::Closure {
                                params,
                                return_type,
                                ..
                            } if params.is_empty() => Some(return_type),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    assert!(!reads.is_empty());
                    assert!(
                        reads.iter().all(|ty| **ty == expected),
                        "{kind}/{form}/{default}: {reads:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn default_parameter_write_contract_survives_initial_read_refinement() {
        let source =
            include_str!("../../../tests/fixtures/undefined_parameter_default_source_types.ts");
        let (_, diagnostics) = super::super::test_support::run(source);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn nested_parameter_type_trials_have_bounded_growth() {
        fn expression_count(depth: usize) -> usize {
            let mut initializer = String::from("7");
            for _ in 0..depth {
                initializer = format!(
                    "(function(value: number | undefined = {initializer}): number {{ return value; }})()"
                );
            }
            let source = format!(
                "const example: (read?: () => number, value?: number) => number = (read = () => value, value = {initializer}) => read();"
            );
            let (typed, diagnostics) = super::super::test_support::run(&source);
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            typed.exprs_len()
        }
        // Compilation runs on the documented compiler stack; the test
        // harness's default thread is far smaller.
        crate::compiler_thread::on_test_stack(|| {
            let shallow = expression_count(4);
            let deep = expression_count(8);
            assert!(
                deep < shallow * 4,
                "initializer trial growth: {shallow} -> {deep}"
            );
        });
    }

    #[test]
    fn nested_unannotated_default_function_expressions_have_bounded_growth() {
        fn expression_count(depth: usize) -> usize {
            let mut expr = String::from("7");
            for _ in 0..depth {
                expr = format!("(function self(value = {expr}): number {{ return value; }})()");
            }
            let source = format!("function main(): number {{ return {expr}; }}");
            let (typed, diagnostics) = super::super::test_support::run(&source);
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            typed.exprs_len()
        }
        crate::compiler_thread::on_test_stack(|| {
            let shallow = expression_count(4);
            let deep = expression_count(8);
            assert!(
                deep < shallow * 4,
                "unannotated function-expression trial growth: {shallow} -> {deep}"
            );
        });
    }

    #[test]
    fn earlier_default_closure_retains_later_inferred_undefined() {
        for later_default in ["optionalValue()", "7"] {
            let source = format!(
                "function optionalValue(): number | undefined {{ return undefined; }}
                 function readLater(read: () => number | undefined = () => value,
                                    value = {later_default}): number | undefined {{
                   return read();
                 }}"
            );
            let (typed, diagnostics) = super::super::test_support::run(&source);
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let return_type = typed
                .expr_ids()
                .unwrap()
                .find_map(|id| match &typed.try_expr(id).unwrap().kind {
                    TypedExprKind::Closure { return_type, .. } => Some(return_type),
                    _ => None,
                })
                .expect("earlier default closure");
            let expected = if later_default == "7" {
                Type::Number
            } else {
                Type::union(vec![Type::Number, Type::Undefined])
            };
            assert_eq!(*return_type, expected);
        }
    }

    #[test]
    fn mutable_pattern_declaration_slots_keep_literal_unions() {
        let (typed, diagnostics) = super::super::test_support::run_with_lowered_patterns(
            r#"
            function objectKind({ kind }: { kind: "A" | "B" }): "A" | "B" {
                const initial: "A" | "B" = kind;
                kind = "B";
                return initial;
            }
            function tupleValue([value = 1]: [(1 | 3)?] = []): 1 | 3 {
                const initial: 1 | 3 = value;
                value = 3;
                return initial;
            }
            "#,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let bindings: std::collections::BTreeMap<_, _> = typed
            .parameter_initializations
            .iter()
            .filter_map(|id| match &typed.try_stmt(*id).unwrap().kind {
                TypedStmtKind::Let { name, ty, .. } => Some((name.name.as_str(), ty.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            bindings.get("kind"),
            Some(&Type::union(vec![
                Type::StringLiteral("A".into()),
                Type::StringLiteral("B".into()),
            ])),
        );
        assert_eq!(
            bindings.get("value"),
            Some(&Type::union(vec![
                Type::NumberLiteral(crate::types::LiteralF64(1.0)),
                Type::NumberLiteral(crate::types::LiteralF64(3.0)),
            ])),
        );
    }

    #[test]
    fn overload_selection_checks_unannotated_callback_defaults() {
        let cb_type = |param_ty: Type, ret_ty: Type| Type::Function {
            generics: Default::default(),
            params: vec![crate::ObjectField::widen_optional(true, param_ty)],
            ret: Box::new(ret_ty),
            predicate: None,
            has_rest: false,
            optional: 1,
        };
        let mut pkg = crate::PackageDeclaration::with_package("@demo/overloads");
        pkg.values.insert(
            "run".into(),
            crate::ValueSymbol {
                name: "run".into(),
                mangled_name: crate::mangle::package_symbol("@demo/overloads", "run"),
                declaration_span: crate::Span::at(crate::FileId(0)),
                kind: crate::ValueKind::Function {
                    generics: Default::default(),
                    params: vec![crate::Param::new("cb", cb_type(Type::String, Type::String))],
                    ret: Type::String,
                    type_predicate: None,
                    doc: None,
                    overloads: vec![crate::MethodOverload {
                        generics: Default::default(),
                        params: vec![crate::Param::new("cb", cb_type(Type::Number, Type::Number))],
                        ret: Type::Number,
                        predicate: None,
                    }],
                },
                type_only: false,
            },
        );
        pkg.values.insert(
            "runVoid".into(),
            crate::ValueSymbol {
                name: "runVoid".into(),
                mangled_name: crate::mangle::package_symbol("@demo/overloads", "runVoid"),
                declaration_span: crate::Span::at(crate::FileId(0)),
                kind: crate::ValueKind::Function {
                    generics: Default::default(),
                    params: vec![crate::Param::new("cb", cb_type(Type::String, Type::Void))],
                    ret: Type::String,
                    type_predicate: None,
                    doc: None,
                    overloads: vec![crate::MethodOverload {
                        generics: Default::default(),
                        params: vec![crate::Param::new("cb", cb_type(Type::Number, Type::Void))],
                        ret: Type::Number,
                        predicate: None,
                    }],
                },
                type_only: false,
            },
        );

        let source = r#"
            import { run, runVoid } from "@demo/overloads";
            const a: number = run((x = 1) => x + 4);
            const b: string = run((x = "hi") => x.toUpperCase());
            const c: number = runVoid((x = 1) => {});
            const d: string = runVoid((x = "hi") => {});
        "#;
        let (_, diagnostics) = super::super::test_support::run_with_packages(source, &[&pkg]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn nested_function_declarations_inside_defaults_have_bounded_growth() {
        fn expression_count(depth: usize) -> usize {
            let mut expr = String::from("7");
            for i in 0..depth {
                expr = format!(
                    "(() => {{ function f{i}(v = {expr}): number {{ return v; }} return f{i}(); }})()"
                );
            }
            let source = format!("function main(): number {{ return {expr}; }}");
            let (typed, diagnostics) = super::super::test_support::run(&source);
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            typed.exprs_len()
        }
        crate::compiler_thread::on_test_stack(|| {
            let shallow = expression_count(4);
            let deep = expression_count(8);
            assert!(
                deep < shallow * 4,
                "nested function-in-default trial growth: {shallow} -> {deep}"
            );
        });
    }

    #[test]
    fn named_function_expression_self_preserves_narrowed_default_soundness() {
        let source = r#"
            function bad(): number {
                const x: number | string = 1;
                if (typeof x === "number") {
                    const f = function self(a = x): number {
                        if (a > 0) return self("not a number");
                        return a;
                    };
                    return f();
                }
                return 0;
            }
        "#;
        let (_, diagnostics) = super::super::test_support::run(source);
        assert!(
            !diagnostics.is_empty(),
            "expected type error calling self(\"not a number\") when default `x` narrowed to number"
        );
    }

    #[test]
    fn circular_unannotated_defaults_report_diagnostic_instead_of_leaking_error() {
        let source = r#"
            function main(): number {
                function f(a = () => b, b = a()): number {
                    return a();
                }
                return f();
            }
        "#;
        let (_, diagnostics) = super::super::test_support::run(source);
        assert!(
            !diagnostics.is_empty(),
            "expected diagnostic for circular unannotated defaults"
        );
    }

    #[test]
    fn named_function_expression_self_rejects_bad_recursive_default_calls() {
        for source in [
            r#"
                const self = 42;
                const f = function self(a = self): number { return self(1); };
            "#,
            r#"
                const f = function self(a = () => self()): number { return self(() => "bad"); };
            "#,
            r#"
                const f = function self(n = 3, g = () => self(n - 1)): number {
                    return n <= 0 ? 0 : n + self(n - 1, () => "wrong");
                };
            "#,
            r#"
                const f = function self(n = 3, g = () => self("wrong")): number {
                    return n <= 0 ? 0 : g();
                };
            "#,
            r#"
                const f = function self<T>(x: T, g = (h = self) => h(x)): number {
                    if (typeof x === "number") {
                        return self("call", (h?: <U>(a: U, b?: unknown) => number) => {
                            return h ? h("boom", 123) : 0;
                        });
                    }
                    if (x === "call") {
                        return g(self);
                    }
                    return g();
                };
            "#,
        ] {
            let (_, diagnostics) = super::super::test_support::run(source);
            assert!(
                !diagnostics.is_empty(),
                "expected type error for invalid self-recursive default call:\n{source}"
            );
        }
    }
}
