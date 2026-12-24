//! Overload selection reuses ordinary argument inference, including contextual
//! callback types and generic constraints, without committing rejected trials.
use std::collections::BTreeMap;

use super::Inferer;
use super::expr::{CallLift, StaticCallTarget};
use crate::compiler_error::CompilerFailure;
use crate::lower_patterns::is_pattern_param;
use crate::{
    ArrowBody, ExprId, ExprKind, Ident, MethodOverload, MethodSig, Param, Span, Type,
    TypeAnnotation, TypedExprKind,
};

impl Inferer<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_overloaded_method_call(
        &mut self,
        receiver: ExprId,
        iface: crate::MangledName,
        member: crate::Member,
        signature: MethodSig,
        bindings: BTreeMap<String, Type>,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mut candidates: Vec<_> = signature.signatures().collect();
        sort_literal_signatures_first(&mut candidates, |candidate| &candidate.params);
        let winner = self.select_overload(
            &candidates,
            &args,
            span,
            |candidate| &candidate.params,
            |this, candidate| {
                this.infer_single_method_candidate(
                    receiver,
                    iface.clone(),
                    member.clone(),
                    candidate.clone(),
                    bindings.clone(),
                    type_args.clone(),
                    args.clone(),
                    expected,
                    span,
                    true,
                )?;
                Ok(())
            },
        )?;
        let Some(position) = winner else {
            let receiver_ty = self
                .typed_ast
                .try_expr(receiver)
                .map_err(super::arena_failure)?
                .ty
                .clone();
            let help = candidates
                .iter()
                .map(|sig| {
                    self.format_signature(super::format_signature::SignatureKind::Method {
                        receiver_ty: &receiver_ty,
                        member: member.key(),
                        sig,
                    })
                })
                .collect();
            self.error_with_help(
                span,
                format!(
                    "no overload of {} accepts these arguments",
                    member.key().describe()
                ),
                help,
            );
            self.walk_rejected_call_args(&args)?;
            return Ok((TypedExprKind::Undefined, Type::Error));
        };
        self.infer_single_method_candidate(
            receiver,
            iface,
            member,
            candidates.remove(position),
            bindings,
            type_args,
            args,
            expected,
            span,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_single_method_candidate(
        &mut self,
        receiver: ExprId,
        iface: crate::MangledName,
        member: crate::Member,
        sig: MethodSig,
        bindings: BTreeMap<String, Type>,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
        in_trial: bool,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let bindings: BTreeMap<_, _> = bindings
            .into_iter()
            .filter(|(name, _)| !sig.generics.names.contains(name))
            .collect();
        if bindings.is_empty() && sig.generics.is_empty() {
            self.infer_method_call_inner(
                receiver, iface, member, sig, type_args, args, span, in_trial,
            )
        } else {
            self.infer_generic_method_call_inner(
                receiver, iface, member, sig, bindings, type_args, args, expected, span, in_trial,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_overloaded_function_call(
        &mut self,
        display: &str,
        callee_span: Span,
        target: StaticCallTarget<'_>,
        mut candidates: Vec<MethodOverload>,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        sort_literal_signatures_first(&mut candidates, |candidate| &candidate.params);
        let winner = self.select_overload(
            &candidates,
            &args,
            span,
            |candidate| &candidate.params,
            |this, candidate| {
                this.infer_single_function_candidate(
                    display,
                    callee_span,
                    StaticCallTarget {
                        package: target.package,
                        symbol: target.symbol,
                        mangled: target.mangled.clone(),
                    },
                    candidate.clone(),
                    type_args.clone(),
                    args.clone(),
                    expected,
                    span,
                )?;
                Ok(())
            },
        )?;
        let Some(position) = winner else {
            let help = candidates
                .iter()
                .map(|sig| {
                    self.format_signature(super::format_signature::SignatureKind::Function {
                        name: display,
                        predicate: sig.predicate.as_ref(),
                        generics: &sig.generics,
                        params: &sig.params,
                        ret: &sig.ret,
                        doc: None,
                    })
                })
                .collect();
            self.error_with_help(
                span,
                format!("no overload of `{display}` accepts these arguments"),
                help,
            );
            self.walk_rejected_call_args(&args)?;
            return Ok((TypedExprKind::Undefined, Type::Error));
        };
        self.infer_single_function_candidate(
            display,
            callee_span,
            target,
            candidates.remove(position),
            type_args,
            args,
            expected,
            span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_single_function_candidate(
        &mut self,
        display: &str,
        callee_span: Span,
        target: StaticCallTarget<'_>,
        candidate: MethodOverload,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if !candidate.generics.is_empty() {
            return self.infer_generic_call(
                Ident {
                    name: display.to_string(),
                    span: callee_span,
                },
                candidate.generics,
                candidate.params,
                candidate.ret,
                target.mangled,
                candidate.predicate,
                type_args,
                args,
                expected,
                span,
                super::generic::GenericCallee::Function,
            );
        }
        if let Some(targs) = &type_args {
            self.error(
                span,
                format!(
                    "type arguments are only valid on generic functions; got {} argument(s)",
                    targs.len(),
                ),
            );
        }
        let typed_args = self.bind_param_call_args(
            &candidate.params,
            &candidate.ret,
            CallLift::Function { name: display },
            &args,
            span,
        )?;
        self.static_call_expr(
            target,
            typed_args,
            candidate.predicate.map(Box::new),
            &candidate.ret,
            span,
        )
    }

    /// The first candidate the call matches without an error. Otherwise, among
    /// candidates whose errors all lie in the callback arguments' own code, the
    /// one with the fewest errors, the earliest on a tie: the call then reports
    /// those errors rather than "no overload".
    fn select_overload<C>(
        &mut self,
        candidates: &[C],
        args: &[ExprId],
        span: Span,
        params: impl Fn(&C) -> &[Param],
        mut infer_candidate: impl FnMut(&mut Self, &C) -> Result<(), CompilerFailure>,
    ) -> Result<Option<usize>, CompilerFailure> {
        let callback_code = self.callback_code_spans(args)?;
        // Position and error count. A callback that returns the wrong type for
        // a candidate adds an error, so fewer errors means a closer match.
        let mut best_callback_failure: Option<(usize, usize)> = None;
        for (position, candidate) in candidates.iter().enumerate() {
            if !self.type_limits.spend_work(1) {
                return self.type_size_checkpoint(Some(span)).and_then(|()| {
                    Err(super::inference_failure(
                        "overload selection budget exhausted",
                    ))
                });
            }
            let error_spans = self.with_expression_trial(|this| {
                let diagnostics_before = this.diagnostics.len();
                infer_candidate(this, candidate)?;
                Ok(this
                    .diagnostics
                    .iter()
                    .skip(diagnostics_before)
                    .filter(|diagnostic| diagnostic.severity == crate::Severity::Error)
                    .map(|diagnostic| diagnostic.span)
                    .collect::<Vec<_>>())
            })?;
            if error_spans.is_empty() {
                return Ok(Some(position));
            }
            let in_callback_code = error_spans
                .iter()
                .all(|error| callback_code.iter().any(|code| code.encloses(*error)));
            if in_callback_code
                && best_callback_failure.is_none_or(|(_, fewest)| error_spans.len() < fewest)
                && !self.lacks_type_guard(params(candidate), args)?
            {
                best_callback_failure = Some((position, error_spans.len()));
            }
        }
        Ok(best_callback_failure.map(|(position, _)| position))
    }

    /// Whether `params` take a type guard where the call passes a function
    /// literal that does not declare one. Inference leaves this mismatch out
    /// once it has reported an error in the literal.
    fn lacks_type_guard(&self, params: &[Param], args: &[ExprId]) -> Result<bool, CompilerFailure> {
        for (param, &arg) in params.iter().zip(args) {
            if let Type::Function {
                predicate: Some(_), ..
            } = param.ty.peel()
                && let Some(function) = super::expr::function_literal(self.ast, arg)?
                && let ExprKind::Arrow {
                    type_predicate: None,
                    ..
                } = &self
                    .ast
                    .try_expr(function)
                    .map_err(super::arena_failure)?
                    .kind
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The parts of each function literal in `args` whose errors are its own:
    /// the body, return annotation, type predicate, parameter defaults and
    /// unannotated parameter patterns. An error at any other parameter is a
    /// mismatch with the overload.
    fn callback_code_spans(&self, args: &[ExprId]) -> Result<Vec<Span>, CompilerFailure> {
        let mut spans = Vec::new();
        for &arg in args {
            let Some(function) = super::expr::function_literal(self.ast, arg)? else {
                continue;
            };
            let function = self.ast.try_expr(function).map_err(super::arena_failure)?;
            let ExprKind::Arrow {
                params,
                return_type,
                type_predicate,
                body,
                ..
            } = &function.kind
            else {
                continue;
            };
            for param in params {
                if param.ty.is_none() && is_pattern_param(&param.name.name) {
                    spans.push(param.name.span);
                }
                if let Some(default) = param.default {
                    spans.push(self.expr_span(default)?);
                }
            }
            spans.extend(return_type.as_ref().map(|ty| ty.span));
            spans.extend(type_predicate.as_ref().map(|predicate| predicate.span));
            spans.push(match body {
                ArrowBody::Expr(body) => self.expr_span(*body)?,
                ArrowBody::Block(body) => {
                    self.ast.try_stmt(*body).map_err(super::arena_failure)?.span
                }
            });
        }
        Ok(spans)
    }

    fn expr_span(&self, expr: ExprId) -> Result<Span, CompilerFailure> {
        Ok(self.ast.try_expr(expr).map_err(super::arena_failure)?.span)
    }
}

/// TypeScript places signatures declaring a literal parameter before general
/// signatures. Aliases and literal unions do not specialize.
fn sort_literal_signatures_first<C>(candidates: &mut [C], params: impl Fn(&C) -> &[Param]) {
    candidates.sort_by_key(|candidate| {
        !params(candidate).iter().any(|param| {
            matches!(
                param.ty,
                Type::StringLiteral(_)
                    | Type::NumberLiteral(_)
                    | Type::BooleanLiteral(_)
                    | Type::BigIntLiteral(_)
                    | Type::Null
            )
        })
    });
}
