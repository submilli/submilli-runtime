use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;

use crate::{
    BinOp, BindingKind, Diagnostic, ExprId, ExprKind, Ident, Severity, Span, StmtId, StmtKind,
    Type, TypedExpr, TypedExprKind, TypedStmt, TypedStmtKind, ValueKind,
};

use super::classes::{FieldRw, StaticResolution};
use super::{Inferer, assignable, narrowing};

/// Outcome of peeking at `ClassName.member` on the left of a write.
pub(super) enum StaticWrite {
    /// The receiver is not a bare class name; fall through to instance-field inference.
    NotClassName,
    /// Diagnostic already reported; the caller poisons its own statement or expression.
    Rejected { receiver: Ident },
    Resolved {
        /// The receiver class's mangled name (for descendant narrowing invalidation).
        class_mangled: crate::MangledName,
        /// The receiver class's static global — `B.x` writes `B`'s own slot, leaving `A.x` alone.
        mangled: crate::MangledName,
        ty: Type,
    },
}

/// `ty` with its literal types widened to their base types, through aliases.
/// A type with none keeps its spelling.
pub(super) fn widen_literal_members(ty: Type) -> Type {
    fn widen(ty: &Type) -> Type {
        match ty.peel() {
            Type::Union(members) => Type::union(members.iter().map(widen).collect()),
            peeled => peeled.widen_literal(),
        }
    }
    let widened = widen(&ty);
    if widened == *ty.peel() { ty } else { widened }
}

impl Inferer<'_> {
    /// Returns `None` for type-space-only declarations (`interface`, `type`, `import`);
    /// callers `filter_map` those away.
    pub(super) fn infer_stmt(
        &mut self,
        stmt_id: StmtId,
    ) -> Result<Option<StmtId>, CompilerFailure> {
        self.infer_stmt_with_binding_literals(stmt_id, false)
    }

    pub(super) fn infer_parameter_binding_stmt(
        &mut self,
        stmt_id: StmtId,
    ) -> Result<Option<StmtId>, CompilerFailure> {
        self.infer_stmt_with_binding_literals(stmt_id, true)
    }

    fn infer_stmt_with_binding_literals(
        &mut self,
        stmt_id: StmtId,
        preserve_binding_literals: bool,
    ) -> Result<Option<StmtId>, CompilerFailure> {
        let stmt = self
            .ast
            .try_stmt(stmt_id)
            .map_err(super::arena_failure)?
            .clone();
        let span = stmt.span;
        // As in `infer_expr`: a limit pending before this statement belongs to
        // whatever enclosing check met it.
        let limit_was_pending = self.type_limits.limit_reached();
        // The flag describes only the dead code right after the switch; a
        // statement that runs ends it.
        if self.reachable {
            self.unreachable_by_exhaustive_switch = false;
        }
        // Propagate once after dispatch: per-arm `?` creates large temporary
        // results that inflate every recursive frame in debug builds.
        let typed_kind = (match stmt.kind {
            StmtKind::Let {
                name,
                ty,
                value,
                doc,
            } => self.infer_let_statement(name, ty, value, doc, preserve_binding_literals),
            StmtKind::Const {
                name,
                ty,
                value,
                doc,
            } => self.infer_const_statement(name, ty, value, doc),
            // Declared and assigned by its block (`declare_nested_functions`). A
            // brace-less body is reported by the parser but still wrapped in a
            // block, so every one has one.
            StmtKind::Function { .. } => return Ok(None),
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.infer_if_statement(condition, then_block, else_block, span),
            StmtKind::While { condition, body } => self.without_argument_memo(|this| {
                let (condition, _, body) =
                    this.infer_condition_first_loop(Some(condition), None, body, span)?;
                Ok(TypedStmtKind::While {
                    condition: condition.ok_or_else(|| {
                        super::inference_failure("missing inferred while condition")
                    })?,
                    body,
                })
            }),
            StmtKind::For {
                init,
                condition,
                update,
                body,
            } => self.without_argument_memo(|this| {
                this.check_for_pattern_init_captures(stmt_id, span);
                this.scopes.push();
                let mut typed_init = Vec::with_capacity(init.len());
                for id in init {
                    typed_init.extend(this.infer_stmt(id)?);
                }
                // Init-scope bindings persist across iterations, so the body's
                // scope floor, taken in `infer_condition_first_loop`, sits
                // above them.
                let (typed_cond, typed_update, typed_body) =
                    this.infer_condition_first_loop(condition, update, body, span)?;
                this.scopes.pop();
                // The init scope is popped after the fold, so anything the fold
                // installed that is rooted in it is now unreadable.
                this.drop_out_of_scope_narrowings();
                Ok(TypedStmtKind::For {
                    init: typed_init,
                    condition: typed_cond,
                    update: typed_update,
                    body: typed_body,
                })
            }),
            StmtKind::ForOf {
                binding_kind,
                name,
                ty: ann,
                iter,
                body,
            } => self.without_argument_memo(|this| {
                this.infer_for_of_statement(binding_kind, name, ann, iter, body, span)
            }),
            StmtKind::DoWhile { body, condition } => self
                .without_argument_memo(|this| this.infer_do_while_statement(body, condition, span)),
            StmtKind::Switch {
                discriminant,
                cases,
                default,
            } => self.infer_switch(stmt_id, discriminant, cases, default, span),
            StmtKind::Break => {
                if self.loop_depth == 0 && self.switch_depth == 0 {
                    self.error_with_help(
                        span,
                        ts::jump_crosses_function_boundary(),
                        vec![ts::break_outside_loop_or_switch()],
                    );
                } else if self.reachable {
                    self.record_break_exit();
                }
                self.reachable = false;
                Ok(TypedStmtKind::Break)
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.error_with_help(
                        span,
                        ts::jump_crosses_function_boundary(),
                        vec![ts::continue_outside_loop()],
                    );
                } else {
                    // `continue` is transparent to switch — skip to the innermost Loop frame.
                    if self.reachable
                        && let Some(target_idx) = self
                            .pending_joins
                            .iter()
                            .rposition(|f| matches!(f.kind, narrowing::PendingJoinKind::Loop))
                    {
                        let base = self.pending_joins[target_idx].narrow_depth;
                        let (env, _) = self.snapshot_active_narrowings(0);
                        let (_, assigned) = self.snapshot_active_narrowings(base);
                        let snap = (env, assigned);
                        self.pending_joins[target_idx].continues.push(snap);
                    }
                }
                self.reachable = false;
                Ok(TypedStmtKind::Continue)
            }
            StmtKind::Return(value) => self.infer_return(value, span),
            StmtKind::Expr(expr_id) => {
                // `infer_super_call` takes the flag; cleared here too for a
                // statement whose inference never reaches it.
                self.super_call_is_statement = self.is_super_call(expr_id)?;
                let (typed_id, _) = self.infer_expr(expr_id, None)?;
                self.super_call_is_statement = false;
                self.narrow_after_assertion(typed_id, span)?;
                Ok(TypedStmtKind::Expr(typed_id))
            }
            StmtKind::Block(stmts) => {
                self.scopes.push();
                // Propagate `assigned` so enclosing blocks invalidate narrowings on reassigned paths.
                self.push_narrow_frame(crate::typechecker::infer::narrowing::NarrowEnv::new());
                let mut typed_stmts = self.declare_nested_functions(stmt_id, &stmts)?;
                typed_stmts.extend(self.block_stmts_with_drain(&stmts, span)?);
                let (inner_narrowings, inner_assigned) = self.pop_narrow_frame_capture()?;
                let exits_normally = self.reachable;
                let surviving = if exits_normally {
                    inner_narrowings
                } else {
                    narrowing::NarrowEnv::new()
                };
                self.scopes.pop();
                self.merge_assigned_into_outer(inner_assigned, span);
                // Both assignments and guards describe the block's normal exit.
                // Installation filters out bindings whose lexical scope just ended.
                if !surviving.is_empty() {
                    self.install_joined_narrowings(surviving, span)?;
                }
                Ok(TypedStmtKind::Block(typed_stmts))
            }
            StmtKind::Assign { target, value } => self.infer_assign(target, value),
            StmtKind::AssignField {
                receiver,
                field_name,
                value,
            } => self.infer_assign_field(receiver, field_name, value),
            StmtKind::AssignIndex {
                receiver,
                index,
                value,
            } => self.infer_assign_index(receiver, index, value, span),
            StmtKind::CompoundAssign {
                target,
                op,
                op_span,
                value,
            } => self.infer_compound_assign(target, op, op_span, value, span),
            StmtKind::CompoundAssignField {
                receiver,
                field_name,
                op,
                op_span,
                value,
            } => self.infer_compound_assign_field(receiver, field_name, op, op_span, value),
            StmtKind::CompoundAssignIndex {
                receiver,
                index,
                op,
                op_span,
                value,
            } => self.infer_compound_assign_index(receiver, index, op, op_span, value, span),
            StmtKind::InterfaceDecl { .. }
            | StmtKind::ClassDecl { .. }
            | StmtKind::EnumDecl { .. }
            | StmtKind::TypeAliasDecl { .. } => {
                // Bound in `signatures()?`; classes are checked in `infer_classes`.
                // Lowering lifts block-local interfaces, aliases and enums to the
                // top level, and a nested class is a parse error.
                return Ok(None);
            }
            StmtKind::Import { .. } => {
                // Parser rejects nested imports; this arm is dead code.
                return Ok(None);
            }
            StmtKind::ExportFrom { .. } => {
                // Re-exports never appear in a statement body (parser rejects
                // nested `export`); `collect_exports` handles top-level ones.
                return Ok(None);
            }
            StmtKind::Throw { value } => {
                let error_ty = Type::prelude_error_class();
                let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
                let (typed_value, value_ty) = self.infer_expr(value, Some(&error_ty))?;
                if !matches!(value_ty, Type::Error)
                    && !assignable(&value_ty, &error_ty, self.resolver())
                {
                    self.drop_contextual_mismatch(value_span, &error_ty, &value_ty);
                    self.error_with_help(
                        value_span,
                        format!("expected `Error`, got `{value_ty}`"),
                        vec![
                            "throw `new Error(\"...\")` or an instance of a class that `extends Error`"
                                .to_string(),
                        ],
                    );
                }
                self.reachable = false;
                Ok(TypedStmtKind::Throw { value: typed_value })
            }
            StmtKind::Try {
                body,
                catches,
                finally,
            } => self.infer_try(body, catches, finally, span),
            StmtKind::LetPattern { .. }
            | StmtKind::ConstPattern { .. }
            | StmtKind::ForOfPattern { .. } => {
                return Err(super::inference_failure(
                    "destructuring patterns must be lowered before inference",
                ));
            }
            StmtKind::ObjectRest {
                is_const,
                name,
                source,
                exclude,
                ty,
                doc,
            } => {
                let (typed_value, narrowed) =
                    self.infer_object_rest_value(source, &exclude, ty.as_ref(), span)?;
                self.scopes
                    .insert(name.name.clone(), narrowed.clone(), is_const, name.span);
                Ok(if is_const {
                    TypedStmtKind::Const {
                        name,
                        ty: narrowed,
                        value: typed_value,
                        doc,
                    }
                } else {
                    TypedStmtKind::Let {
                        name,
                        ty: narrowed,
                        value: typed_value,
                        boxed: false,
                        doc,
                    }
                })
            }
        })?;
        // Checks a statement makes itself, such as a `return` value against
        // the declared result, meet limits outside any expression.
        if !limit_was_pending {
            self.type_size_checkpoint(Some(span))?;
        }
        Ok(Some(
            self.typed_ast
                .try_push_stmt(TypedStmt {
                    kind: typed_kind,
                    span,
                })
                .map_err(crate::typechecker::arena_failure)?,
        ))
    }

    /// The value `{ ...rest }` binds: `source` without the `exclude`d fields.
    pub(super) fn infer_object_rest_value(
        &mut self,
        source: ExprId,
        exclude: &[Ident],
        annotation: Option<&crate::TypeAnnotation>,
        span: Span,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let hint = annotation.map(|a| self.resolve_type(a)).transpose()?;
        let (typed_source, source_ty) = self.infer_expr(source, hint.as_ref())?;
        if let Some(rest) = self.object_rest(typed_source, &source_ty, exclude, span)? {
            return Ok(rest);
        }
        self.report_unshaped_rest_source(&source_ty, span);
        Ok((typed_source, Type::Error))
    }

    fn report_unshaped_rest_source(&mut self, source_ty: &Type, span: Span) {
        if matches!(source_ty.peel(), Type::Error) {
            return;
        }
        self.error(
            span,
            format!(
                "object rest can only destructure an object with a known shape; source has \
                 type `{source_ty}`",
            ),
        );
    }

    fn infer_return(
        &mut self,
        value: Option<ExprId>,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let typed_value = match value {
            Some(v) => {
                let hint = self.current_return.clone();
                let super::InferredReturnValue {
                    typed: id,
                    ty: value_ty,
                    widened,
                } = self.infer_returned_value_with_widened(v, hint.as_ref())?;
                // Returning reads the value: a missing one becomes `undefined`
                // only when the declared return type names it. An inferred
                // return type has no such contract, so the read decides here.
                if self.inferred_returns.is_none()
                    && let Some(declared) = &hint
                {
                    self.absorb_missing_into(id, declared)?;
                }
                // A closure in a `void` context may return `unknown` (see
                // `infer_arrow`), so a `void` value it returns is run and
                // `undefined` returned in its place.
                let id = if self.returns_into_void_context && value_ty.is_void() {
                    self.push_void_value_as_undefined(id, span)?
                } else {
                    id
                };
                if self.inferred_returns.is_some() {
                    let fresh = self.fresh_literals(id)?;
                    self.record_inferred_return(super::ReturnedValue {
                        source: Some(v),
                        ty: value_ty,
                        widened,
                        fresh,
                        span,
                    });
                }
                let id = if self.reachable {
                    self.check_type_guard_return(id, span)?
                } else {
                    id
                };
                Some(id)
            }
            None => {
                if let Some(ret) = &self.current_return {
                    if matches!(ret.peel(), Type::Void | Type::Error) {
                        None
                    } else {
                        if !super::assignable(&Type::Undefined, ret, self.resolver()) {
                            self.error_with_help(
                                span,
                                ts::type_not_assignable("undefined", ret),
                                vec![format!("expected `return` value of type `{ret}`")],
                            );
                        }
                        Some(self.undefined_return_value(span)?)
                    }
                } else {
                    Some(self.undefined_return_value(span)?)
                }
            }
        };
        if self.reachable
            && let Some(target) = self.pending_joins.iter().rposition(|frame| {
                matches!(
                    frame.kind,
                    narrowing::PendingJoinKind::Function
                        | narrowing::PendingJoinKind::InvokedFunction
                )
            })
            && self.pending_joins[target].kind == narrowing::PendingJoinKind::InvokedFunction
        {
            let base = self.pending_joins[target].narrow_depth;
            let (env, _) = self.snapshot_active_narrowings(0);
            let (_, assigned) = self.snapshot_active_narrowings(base);
            self.pending_joins[target].returns.push((env, assigned));
        }
        self.reachable = false;
        Ok(TypedStmtKind::Return(typed_value))
    }

    /// A bare return completes with the undefined value.
    fn undefined_return_value(&mut self, span: Span) -> Result<ExprId, CompilerFailure> {
        let undefined = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Undefined,
                span,
                ty: Type::Undefined,
            })
            .map_err(crate::typechecker::arena_failure)?;
        self.record_inferred_return(super::ReturnedValue::undefined(span));
        Ok(undefined)
    }

    /// Adds `value` to the returns an unannotated function literal collects
    /// to infer its return type from; other bodies collect none.
    fn record_inferred_return(&mut self, value: super::ReturnedValue) {
        if let Some(collected) = self.inferred_returns.as_mut() {
            collected.push(value);
        }
    }

    /// The `void` expression `effect` run, then the `undefined` it yields.
    fn push_void_value_as_undefined(
        &mut self,
        effect: ExprId,
        span: Span,
    ) -> Result<ExprId, CompilerFailure> {
        let result = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Undefined,
                span,
                ty: Type::Undefined,
            })
            .map_err(crate::typechecker::arena_failure)?;
        self.typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::EffectThen { effect, result },
                span,
                ty: Type::Undefined,
            })
            .map_err(crate::typechecker::arena_failure)
    }

    /// The type a variable declared `declared` holds. Arithmetic written back
    /// (`x += 1`, `x++`, `x = x * 2`) is checked against the base type of the
    /// variable's literal types, as in TypeScript, so its value can leave them.
    /// Closures, other functions and loop heads read the variable as declared,
    /// so it holds that base type everywhere.
    pub(super) fn local_storage_ty(&self, name: &Ident, declared: Type) -> Type {
        if self
            .arithmetic_targets
            .contains(&(name.name.clone(), name.span))
        {
            widen_literal_members(declared)
        } else {
            declared
        }
    }

    /// [`local_storage_ty`](Self::local_storage_ty) for a module variable.
    pub(super) fn global_storage_ty(&self, name: &str, declared: Type) -> Type {
        if self.arithmetic_written_globals.contains(name) {
            widen_literal_members(declared)
        } else {
            declared
        }
    }

    fn infer_let_statement(
        &mut self,
        name: Ident,
        ty: Option<crate::TypeAnnotation>,
        value: ExprId,
        doc: Option<crate::DocComment>,
        preserve_binding_literals: bool,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let hint = ty
            .as_ref()
            .map(|a| self.resolve_type_in_flow(a))
            .transpose()?;
        if self.ast.implicit_initializers.contains(&value) {
            return self.infer_uninitialized_let(name, hint, value, doc);
        }
        let component_hint = self.destructuring_default_hint(hint.as_ref(), value)?;
        // The value keeps its literal types for the binding's initial
        // narrowing: `let done = false` reads as `false` until reassigned.
        let (typed_value, value_ty) = self.infer_expr_keeping_literals(
            value,
            hint.as_ref().or(component_hint.as_ref()),
            true,
        )?;
        self.drop_selected_default_mismatch(component_hint.as_ref(), value, &value_ty)?;
        let (value_ty, holds_missing) =
            self.absorb_initializer(&name, hint.as_ref(), typed_value, value_ty)?;
        // A `let` is reassignable, so a fresh literal type widens: `const a = 1;
        // let b = a;` binds `number`, not `1`. A literal type the value got from
        // a declaration stays (`let v = c` with `c: "x"` is `"x"`), and an
        // explicit annotation is honoured as written. Parameter patterns
        // inherit their member's declared type despite being mutable. A fresh
        // literal an unannotated pattern's default supplies widens, while a
        // defaulted binding of an annotated pattern takes its member's
        // written type.
        let annotated_default = self.annotated_default_binding_type(value, &value_ty)?;
        let keeps_literals =
            preserve_binding_literals && !self.ast.binding_defaults.contains_key(&value);
        let bound = match (hint, annotated_default) {
            (Some(hint), _) => hint,
            (None, Some(component)) => component,
            (None, None) if keeps_literals => value_ty.clone(),
            (None, None) => self.widen_fresh_literals(typed_value, &value_ty)?,
        };
        let bound = self.evolving_storage_type(&name, bound);
        let bound = self.pattern_binding_storage_type(value, bound)?;
        let bound = self.local_storage_ty(&name, bound);
        let origin = self.initializer_literal_origin(ty.is_some(), typed_value, &bound)?;
        self.scopes.insert_with_literal_origin(
            name.name.clone(),
            bound.clone(),
            false,
            name.span,
            origin,
        );
        self.scopes.mark_statement_local(&name.name);
        // A destructured parameter's binding narrows its siblings as a
        // destructured `const` does, while no write reaches it.
        if ty.is_none() && self.reads_pattern_parameter(value)? {
            self.record_aliased_condition(&name.name, typed_value);
        }
        if holds_missing {
            self.hold_initializer_read(&name.name, name.span, typed_value)?;
        }
        let storage = self.settle_local_initializer(
            &name,
            ty.is_some(),
            value,
            typed_value,
            value_ty,
            &bound,
        )?;
        Ok(TypedStmtKind::Let {
            name,
            ty: storage.unwrap_or(bound),
            value: typed_value,
            boxed: false,
            doc,
        })
    }

    /// Keep the initial `undefined` in storage and flow, while writes must fit
    /// the annotation. Reads of a non-optional binding require an assigned path.
    fn infer_uninitialized_let(
        &mut self,
        name: Ident,
        declared: Option<Type>,
        value: ExprId,
        doc: Option<crate::DocComment>,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let declared = self.local_storage_ty(&name, declared.unwrap_or(Type::Unknown));
        let (typed_value, value_ty) = self.infer_expr(value, None)?;
        if super::assignable::assignable(&Type::Undefined, &declared, self.resolver()) {
            self.scopes
                .insert(name.name.clone(), declared.clone(), false, name.span);
        } else {
            self.scopes
                .insert_uninitialized(name.name.clone(), declared.clone(), name.span);
        }
        self.scopes.mark_statement_local(&name.name);
        let storage = self
            .scopes
            .get(&name.name)
            .ok_or_else(|| super::inference_failure("binding just inserted"))?
            .storage_type()
            .clone();
        self.narrow_local_initializer(&name, &storage, value_ty)?;
        Ok(TypedStmtKind::Let {
            name,
            ty: storage,
            value: typed_value,
            boxed: false,
            doc,
        })
    }

    /// The type a binding takes from `value` of type `value_ty` when `value`
    /// is the lowered default of a pattern whose type is written: the
    /// component it binds, which the default must fit, without `undefined`,
    /// as in TypeScript. The default's literal doesn't widen it, and a narrowed
    /// initializer doesn't narrow it.
    pub(super) fn annotated_default_binding_type(
        &self,
        value: ExprId,
        value_ty: &Type,
    ) -> Result<Option<Type>, CompilerFailure> {
        let Some(binding_default) = self.ast.binding_defaults.get(&value) else {
            return Ok(None);
        };
        if !binding_default.annotated {
            return Ok(None);
        }
        let saved = &binding_default.saved;
        // A module-level pattern saves its component in a module global.
        let component = match self.scopes.get(&saved.name) {
            Some(local) => local.write_type(),
            None => match self.top_symbols.get(&saved.name).map(|entry| &entry.kind) {
                Some(ValueKind::Const { ty, .. } | ValueKind::Let { ty, .. }) => ty,
                _ => {
                    return Err(
                        super::inference_failure("missing saved destructuring component")
                            .with_span(saved.span),
                    );
                }
            },
        };
        let component = super::param_defaults::without_undefined(component);
        Ok(Some(Type::union(vec![component, value_ty.clone()])))
    }

    /// The type a destructuring default (`let { tags = [] } = options`) is
    /// checked against: the type of the component it replaces. When the
    /// pattern is annotated the default must fit it, as in TypeScript.
    /// Otherwise the component type is inferred, so only a default that can't
    /// be typed alone takes it as context, and any other default joins it:
    /// `{ a, b = a }` over `{ a: "hi", b: 1 }` binds `b` as `string | number`.
    fn destructuring_default_hint(
        &self,
        declared: Option<&Type>,
        value: ExprId,
    ) -> Result<Option<Type>, CompilerFailure> {
        if declared.is_some() {
            return Ok(None);
        }
        let Some(binding_default) = self.ast.binding_defaults.get(&value) else {
            return Ok(None);
        };
        let default = binding_default.default;
        let empty_object = matches!(
            &self.ast.try_expr(default).map_err(super::arena_failure)?.kind,
            ExprKind::ObjectLiteral { members } if members.is_empty()
        );
        if !binding_default.annotated
            && !empty_object
            && !super::expr::cannot_be_typed_alone(self.ast, default)?
        {
            return Ok(None);
        }
        let saved = &binding_default.saved;
        let binding = self.scopes.get(&saved.name).ok_or_else(|| {
            super::inference_failure("missing saved destructuring component").with_span(saved.span)
        })?;
        // Unannotated, a component that is only `undefined` (a slot past the
        // end of a tuple literal) or `void` says nothing of its default, which
        // then types alone. An annotation's component still checks it.
        let component = binding.write_type();
        let says_nothing = matches!(component.peel(), Type::Undefined | Type::Void);
        Ok((binding_default.annotated || !says_nothing).then(|| component.clone()))
    }

    /// A default that doesn't fit its component is reported at the default;
    /// the lowered `saved === undefined ? default : saved` around it would
    /// report the same mismatch again.
    fn drop_selected_default_mismatch(
        &mut self,
        component_hint: Option<&Type>,
        value: ExprId,
        value_ty: &Type,
    ) -> Result<(), CompilerFailure> {
        if let Some(component) = component_hint {
            let span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
            self.drop_contextual_mismatch(span, component, value_ty);
        }
        Ok(())
    }

    fn infer_const_statement(
        &mut self,
        name: Ident,
        ty: Option<crate::TypeAnnotation>,
        value: ExprId,
        doc: Option<crate::DocComment>,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        // An unannotated `const` keeps the literal types its value passes
        // through, as in TypeScript: `cond ? "a" : null` is `"a" | null` and
        // `x ?? "d"` adds `"d"`. The binding cannot be reassigned, so nothing
        // can invalidate them, and they are fresh, so a `let` copying it widens.
        // A computed value still widens (`const a = 1 + 1` is `number`).
        let hint = ty
            .as_ref()
            .map(|a| self.resolve_type_in_flow(a))
            .transpose()?;
        let component_hint = self.destructuring_default_hint(hint.as_ref(), value)?;
        let (typed_value, value_ty) = self.infer_expr_keeping_literals(
            value,
            hint.as_ref().or(component_hint.as_ref()),
            hint.is_none(),
        )?;
        self.drop_selected_default_mismatch(component_hint.as_ref(), value, &value_ty)?;
        let (value_ty, holds_missing) =
            self.absorb_initializer(&name, hint.as_ref(), typed_value, value_ty)?;
        let origin = self.initializer_literal_origin(ty.is_some(), typed_value, &value_ty)?;
        let bound = hint.unwrap_or_else(|| value_ty.clone());
        let bound = self.evolving_storage_type(&name, bound);
        let bound = self.pattern_binding_storage_type(value, bound)?;
        self.scopes.insert_with_literal_origin(
            name.name.clone(),
            bound.clone(),
            true,
            name.span,
            origin,
        );
        self.scopes.mark_statement_local(&name.name);
        let is_pattern_value = crate::lower_patterns::is_pattern_value(&name.name);
        if is_pattern_value {
            self.pattern_sources.insert(name.name.clone(), typed_value);
        }
        if ty.is_none() {
            self.record_aliased_condition(&name.name, typed_value);
        }
        if holds_missing {
            self.hold_initializer_read(&name.name, name.span, typed_value)?;
        }
        let storage = self.settle_local_initializer(
            &name,
            ty.is_some(),
            value,
            typed_value,
            value_ty,
            &bound,
        )?;
        Ok(TypedStmtKind::Const {
            name,
            ty: storage.unwrap_or(bound),
            value: typed_value,
            doc,
        })
    }

    /// An annotated `let`/`const` initializer whose annotation names
    /// `undefined` takes a missing value. The local then reads as `T`, as tsc
    /// narrows it, holding the read maybe missing (`hold_initializer_read`);
    /// one that can't hold it (`ScopeEntry::can_hold_missing_read`) starts
    /// out maybe `undefined`. Returns the initializer's flow type and whether
    /// the local holds the read.
    fn absorb_initializer(
        &mut self,
        name: &Ident,
        hint: Option<&Type>,
        typed_value: ExprId,
        value_ty: Type,
    ) -> Result<(Type, bool), CompilerFailure> {
        // The binding isn't in scope yet; it is a `let`/`const` local.
        let can_hold = !self.captured_locals.contains(&name.span);
        let absorbed = match hint {
            Some(hint) => self.absorb_missing_into(typed_value, hint)?,
            _ => false,
        };
        let holds_missing = absorbed && can_hold;
        let value_ty = if absorbed && !holds_missing {
            Type::union(vec![value_ty, Type::Undefined])
        } else {
            value_ty
        };
        Ok((value_ty, holds_missing))
    }

    /// The end of a local `let`/`const` declaration, once `name` is in scope
    /// with type `bound`: decides whether it holds a maybe-missing read (see
    /// `missing_reads`) and installs its initial narrowing. `value` is the
    /// source initializer, `typed_value` its typed node and `value_ty` its
    /// flow type. Returns the widened storage of an unannotated maybe-missing
    /// local.
    fn settle_local_initializer(
        &mut self,
        name: &Ident,
        annotated: bool,
        value: ExprId,
        typed_value: ExprId,
        value_ty: Type,
        bound: &Type,
    ) -> Result<Option<Type>, CompilerFailure> {
        let storage = if crate::lower_patterns::is_pattern_value(&name.name) {
            None
        } else {
            self.bind_maybe_missing_local(name, annotated, typed_value, bound)?
        };
        let flow_ty = match self.pattern_binding_flow_type(value)? {
            Some(flow_ty) => flow_ty,
            None => self.assigned_flow_type(bound, annotated, typed_value, value_ty)?,
        };
        // A local holding a maybe-missing read reads as `T`: its value was
        // widened only to be stored, and each use is decided by itself.
        let flow_ty = if storage.is_some() {
            narrowing::strip_undefined(&flow_ty)
        } else {
            flow_ty
        };
        self.narrow_local_initializer(name, bound, flow_ty)?;
        Ok(storage)
    }

    fn infer_if_statement(
        &mut self,
        condition: ExprId,
        then_block: StmtId,
        else_block: Option<StmtId>,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let then_body_span = self
            .ast
            .try_stmt(then_block)
            .map_err(super::arena_failure)?
            .span;
        self.note_if_condition_ands(condition, then_body_span)?;
        let (typed_cond, cond_ty) = self.infer_expr(condition, None)?;
        self.absorb_missing_in_test(typed_cond)?;
        let cond_span = self
            .ast
            .try_expr(condition)
            .map_err(super::arena_failure)?
            .span;
        self.check_condition_ty(&cond_ty, cond_span);
        self.check_constant_truthiness(condition)?;
        self.check_condition_operands(condition, then_body_span)?;
        let (true_env, false_env) = self.predicate_envs(typed_cond)?;
        let entry_reachable = self.reachable;
        let then_possible = self.condition_can_be(typed_cond, true)?;
        let else_possible = self.condition_can_be(typed_cond, false)?;
        let then_span = self
            .ast
            .try_stmt(then_block)
            .map_err(super::arena_failure)?
            .span;
        self.push_narrow_frame(true_env.clone());
        self.reachable = entry_reachable;
        let typed_then = self.infer_if_branch(then_block)?;
        let then_reachable = self.reachable && then_possible;
        let then_narrowings = self.snapshot_active_narrowings(0).0;
        let (_, then_assigned) = self.pop_narrow_frame_capture()?;
        let typed_then = self.wrap_narrow_regions(typed_then, &true_env, then_span)?;
        let (typed_else, else_narrowings, else_assigned, else_reachable) =
            if let Some(b) = else_block {
                let else_span = self.ast.try_stmt(b).map_err(super::arena_failure)?.span;
                self.push_narrow_frame(false_env.clone());
                self.reachable = entry_reachable;
                let typed_else = self.infer_if_branch(b)?;
                let er = self.reachable && else_possible;
                let en = self.snapshot_active_narrowings(0).0;
                let (_, ea) = self.pop_narrow_frame_capture()?;
                let typed_else = self.wrap_narrow_regions(typed_else, &false_env, else_span)?;
                (Some(typed_else), en, ea, er)
            } else {
                // Implicit-else carries the false-side narrowings so
                // `if (x === null) return;` propagates the non-null
                // narrowing past the `if` when the then-branch is unreachable.
                self.push_narrow_frame(false_env.clone());
                let unchanged = self.snapshot_active_narrowings(0).0;
                self.pop_narrow_frame()?;
                (
                    None,
                    unchanged,
                    std::collections::BTreeSet::new(),
                    entry_reachable && else_possible,
                )
            };
        // Neither branch falls through and the condition can't be false: code
        // after the `if` is reached only through the false outcome no value
        // takes. As in TypeScript it still counts as reachable, so an
        // enclosing `else if` chain carries on, and what that outcome rules
        // out reads as `never`.
        let ruled_out_fallthrough = !then_reachable && !else_reachable && !else_possible;
        let (joined_narrowings, joined_assigned) = match (then_reachable, else_reachable) {
            (true, true) => crate::typechecker::infer::narrowing::union_envs(
                then_narrowings,
                then_assigned,
                else_narrowings,
                else_assigned,
            ),
            (true, false) => (then_narrowings, then_assigned),
            (false, true) => (else_narrowings, else_assigned),
            (false, false) if ruled_out_fallthrough => (else_narrowings, else_assigned),
            (false, false) => (
                crate::typechecker::infer::narrowing::NarrowEnv::new(),
                std::collections::BTreeSet::new(),
            ),
        };
        self.reachable =
            then_reachable || else_reachable || (entry_reachable && ruled_out_fallthrough);
        self.merge_assigned_into_outer(joined_assigned, span);
        self.install_joined_narrowings(joined_narrowings, span)?;
        Ok(TypedStmtKind::If {
            condition: typed_cond,
            then_block: typed_then,
            else_block: typed_else,
        })
    }

    fn infer_for_of_statement(
        &mut self,
        binding_kind: crate::BindingKind,
        name: Ident,
        ann: Option<crate::TypeAnnotation>,
        iter: ExprId,
        body: StmtId,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let (typed_iter, iter_ty) = self.infer_expr(iter, None)?;
        let classified = self.classify_for_of_source(&iter_ty);
        let (element_ty, for_of_kind) = if let Some(pair) = classified {
            pair
        } else {
            if !matches!(iter_ty.peel(), Type::Error) {
                // `classify_for_of_source` needs `&mut self`, so the
                // non-null form is classified up front and the probe
                // reads the answer. Same question `nullish_culprit`
                // would ask, since it applies `accepts` to exactly this
                // form.
                let non_null_iterates = super::narrow_scopes::non_null_form(iter_ty.clone())
                    .is_some_and(|t| self.classify_for_of_source(&t).is_some());
                let culprit =
                    self.nullish_culprit(&[(typed_iter, &iter_ty)], |_| non_null_iterates);
                let iter_span = self.ast.try_expr(iter).map_err(super::arena_failure)?.span;
                let message = if super::diagnostics::spells_nullish(&iter_ty) {
                    self.possibly_absent_message(iter_span, &iter_ty)
                } else {
                    ts::not_iterable(&iter_ty)
                };
                let accepted = format!(
                    "`for-of` requires an array, tuple, string, `Iterator<T>`, or \
                     `Iterable<T>`, got `{}`",
                    iter_ty.peel(),
                );
                self.error_with_narrowing_hint(iter_span, message, vec![accepted], culprit)?;
            }
            (Type::Error, crate::ForOfKind::Array)
        };
        let bound_ty = if let Some(a) = ann.as_ref() {
            let declared = self.resolve_type(a)?;
            if !matches!(element_ty, Type::Error)
                && !assignable(&element_ty, &declared, self.resolver())
            {
                self.error_with_help(
                    a.span,
                    ts::for_of_type_annotation(),
                    vec![format!(
                        "loop variable type `{declared}` is not compatible with array element \
                         type `{element_ty}`",
                    )],
                );
            }
            declared
        } else {
            element_ty.clone()
        };
        // Floor taken before the loop-var scope: the loop variable is
        // rebound each iteration, so back-edge narrowings on it don't
        // carry to the next iteration's entry.
        let body_scope_floor = self.scopes.next_scope_id();
        self.scopes.push();
        let bound_ty = self.local_storage_ty(&name, bound_ty);
        let origin = self.element_literal_origin(ann.is_some(), typed_iter)?;
        self.scopes.insert_with_literal_origin(
            name.name.clone(),
            bound_ty.clone(),
            matches!(binding_kind, BindingKind::Const),
            name.span,
            origin,
        );
        let body_span = self.ast.try_stmt(body).map_err(super::arena_failure)?.span;
        let (loop_entry, _) = self.snapshot_active_narrowings(0);
        let entry_reachable = self.reachable;
        self.push_pending_join_frame(narrowing::PendingJoinKind::Loop);
        let outcome = self.run_loop_body_with_fixed_point(
            body,
            narrowing::NarrowEnv::new(),
            body_span,
            body_scope_floor,
            LoopTail::default(),
        )?;
        let frame = self.pop_pending_join_frame()?;
        self.merge_assigned_into_outer(outcome.assigned.clone(), span);
        // Natural exit always reachable — for-of terminates immediately on empty iterable.
        let has_exit = self.fold_exits_into_outer(
            Some(loop_head_env(&loop_entry, &outcome)),
            frame.breaks,
            body_span,
        )?;
        self.reachable = entry_reachable && has_exit;
        self.scopes.pop();
        Ok(TypedStmtKind::ForOf {
            binding_kind,
            name,
            element_ty: bound_ty,
            iter: typed_iter,
            body: outcome.body,
            kind: for_of_kind,
        })
    }

    fn infer_do_while_statement(
        &mut self,
        body: StmtId,
        condition: ExprId,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        // Condition runs after the body, so no entry narrowing for the body.
        let body_span = self.ast.try_stmt(body).map_err(super::arena_failure)?.span;
        let body_scope_floor = self.scopes.next_scope_id();
        let entry_reachable = self.reachable;
        self.push_pending_join_frame(narrowing::PendingJoinKind::Loop);
        let outcome = self.run_loop_body_with_fixed_point(
            body,
            narrowing::NarrowEnv::new(),
            body_span,
            body_scope_floor,
            LoopTail {
                update: None,
                condition: Some(condition),
            },
        )?;
        let frame = self.pop_pending_join_frame()?;
        self.merge_assigned_into_outer(outcome.assigned.clone(), span);
        // The condition runs after any pass that reaches the back edge, not
        // only one whose body falls off its end.
        self.reachable = entry_reachable && outcome.reaches_back_edge;
        let (typed_cond, exit) = self.check_condition_at_loop_head(
            condition,
            &LoopHead::after_every_pass(&outcome),
            body_span,
        )?;
        let natural = exit.filter(|_| outcome.reaches_back_edge);
        let has_exit = self.fold_exits_into_outer(natural, frame.breaks, body_span)?;
        self.reachable = entry_reachable && has_exit;
        Ok(TypedStmtKind::DoWhile {
            body: outcome.body,
            condition: typed_cond,
        })
    }

    fn infer_try(
        &mut self,
        body: StmtId,
        catches: Vec<crate::CatchClause>,
        finally: Option<StmtId>,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let entry_reachable = self.reachable;
        let pending_start = self.pending_exit_counts();
        let super_seen_before = self.super_seen;
        let body_outcome =
            self.infer_isolated_clause(body, entry_reachable, &Default::default())?;
        // A `catch` or `finally` also runs when a `super(...)` before it in the
        // `try` throws, so it counts as before the call. (Only the
        // constructor's own call sets `super_seen`.)
        let prev_super_handler = self.in_super_handler;
        self.in_super_handler |= !super_seen_before && self.super_seen;
        let typed_body = body_outcome
            .body
            .ok_or_else(|| super::inference_failure("try body is a block"))?;
        let mut exits = body_outcome.exit.into_iter().collect::<Vec<_>>();
        let body_assigned = body_outcome.all_writes;
        let mut all_assigned = body_assigned.clone();

        let mut typed_catches = Vec::with_capacity(catches.len());
        // Valid prior arms for the shadow check: (class, display name, anchor span).
        // Arms with an erroneous annotation stay out on both sides to
        // avoid cascading unreachable-arm diagnostics.
        let mut prior: Vec<(crate::MangledName, String, Span)> = Vec::new();
        for clause in catches {
            let clause_ty = self.infer_catch_type(&clause, &mut prior)?;
            self.scopes.push();
            // A `catch` binding is an ordinary mutable local, as in TypeScript.
            self.scopes.insert(
                clause.binding.name.clone(),
                clause_ty.clone(),
                false,
                clause.binding.span,
            );
            let outcome =
                self.infer_isolated_clause(clause.body, entry_reachable, &body_assigned)?;
            exits.extend(outcome.exit);
            all_assigned.extend(outcome.all_writes);
            self.scopes.pop();
            // Catch-property materializations cannot outlive their parameter's scope.
            self.drop_out_of_scope_narrowings();
            if let Some(body) = outcome.body {
                typed_catches.push(crate::TypedCatchClause {
                    binding: clause.binding.clone(),
                    ty: clause_ty,
                    body,
                    boxed: false,
                    span: clause.span,
                });
            }
        }

        let mut post = join_reachable_envs(None, exits);
        // A `super(...)` in a `catch` can throw too, so the `finally` after it
        // counts as before the call as well.
        self.in_super_handler |= !super_seen_before && self.super_seen;
        let typed_finally = finally
            .map(|f| {
                let pending_end = self.pending_exit_counts();
                let outcome = self.infer_isolated_clause(f, entry_reachable, &all_assigned)?;
                self.apply_finally_to_pending(&pending_start, &pending_end, &outcome)?;
                apply_finally_to_exit(&mut post, &outcome);
                all_assigned.extend(outcome.all_writes);
                Ok::<_, CompilerFailure>(outcome.body)
            })
            .transpose()?
            .flatten();
        self.in_super_handler = prev_super_handler;
        self.reachable = entry_reachable && post.is_some();
        self.merge_assigned_into_outer(all_assigned.paths, span);
        if let Some(post) = post {
            self.install_joined_narrowings(post, span)?;
        }

        Ok(TypedStmtKind::Try {
            body: typed_body,
            catches: typed_catches,
            finally: typed_finally,
        })
    }

    fn infer_catch_type(
        &mut self,
        clause: &crate::CatchClause,
        prior: &mut Vec<(crate::MangledName, String, Span)>,
    ) -> Result<Type, CompilerFailure> {
        let error_class = Type::prelude_error_class();
        // `Error` or any class on its `extends` chain. A subclass
        // annotation makes the clause a filter: codegen tests the
        // caught error's nominal identity (vtable brand chain) and
        // tries the next arm — or re-raises — on mismatch.
        let mut annotation_valid = true;
        let clause_ty = if let Some(annotation) = &clause.ty {
            // The filter is the same nominal brand walk `instanceof`
            // uses, so a generic error class is spelled bare and
            // binds at erased args; explicit ones would claim a
            // check the runtime never makes.
            let ty = self.resolve_runtime_class_test(annotation)?;
            let is_error_class = matches!(ty.peel(), Type::ClassRef { .. })
                && assignable(&ty, &error_class, self.resolver());
            if matches!(ty.peel(), Type::Unknown) {
                // Like an untyped catch, `unknown` binds Error: Submilli only
                // allows Error values to be thrown. Normalize before checking
                // arm ordering so this spelling is also a catch-all.
                error_class.clone()
            } else if is_error_class {
                ty
            } else if matches!(ty, Type::Error) {
                annotation_valid = false;
                ty
            } else {
                self.error_with_help(annotation.span, ts::catch_variable_annotation(), vec![format!(
                        "a `catch` binding must be `Error`, `unknown`, or a class extending `Error`; got `{ty}`"
                    ),
                        "remove the annotation (or use `: unknown` or `: Error`) to catch every thrown error; a subclass annotation catches only that error type and re-raises the rest"
                            .to_string(),
                    ]);
                annotation_valid = false;
                error_class.clone()
            }
        } else {
            error_class.clone()
        };

        let anchor = clause.ty.as_ref().map_or(clause.binding.span, |a| a.span);
        if annotation_valid && let Type::ClassRef { mangled, name, .. } = clause_ty.peel() {
            let shadowing = prior
                .iter()
                .find(|(p, _, _)| self.resolver().is_subclass(mangled, p));
            if let Some((prev_mangled, prev_name, prev_span)) = shadowing {
                if prev_mangled == mangled {
                    self.error_with_help_and_notes(
                        anchor,
                        format!("duplicate `catch` clause for `{name}`"),
                        vec![],
                        vec![(*prev_span, "previously caught here".to_string())],
                    );
                } else {
                    self.error_with_help_and_notes(
                        anchor,
                        format!(
                            "unreachable `catch` clause: `{name}` extends `{prev_name}`, which an earlier clause already catches"
                        ),
                        vec![
                            "reorder the clauses so the more specific error class comes first"
                                .to_string(),
                        ],
                        vec![(*prev_span, format!("`{prev_name}` caught here"))],
                    );
                }
            } else {
                prior.push((mangled.clone(), name.clone(), anchor));
            }
        }

        Ok(clause_ty)
    }

    fn pending_exit_counts(&self) -> Vec<(usize, usize, usize)> {
        self.pending_joins
            .iter()
            .map(|frame| {
                (
                    frame.breaks.len(),
                    frame.continues.len(),
                    frame.returns.len(),
                )
            })
            .collect()
    }

    fn apply_finally_to_pending(
        &mut self,
        starts: &[(usize, usize, usize)],
        ends: &[(usize, usize, usize)],
        outcome: &ClauseOutcome,
    ) -> Result<(), CompilerFailure> {
        if self.pending_joins.len() != starts.len() || starts.len() != ends.len() {
            return Err(super::inference_failure(
                "finally pending-frame snapshot lengths differ",
            ));
        }
        for ((frame, start), end) in self.pending_joins.iter_mut().zip(starts).zip(ends) {
            apply_finally_to_transfers(&mut frame.breaks, start.0..end.0, outcome)?;
            apply_finally_to_transfers(&mut frame.continues, start.1..end.1, outcome)?;
            apply_finally_to_transfers(&mut frame.returns, start.2..end.2, outcome)?;
        }
        Ok(())
    }

    fn infer_if_branch(&mut self, body: StmtId) -> Result<StmtId, CompilerFailure> {
        let pending = std::mem::take(&mut self.pending_post_if_materializations);
        let typed = self.infer_stmt(body)?.ok_or_else(|| {
            super::inference_failure("if-branch is a Block, never a type-only decl")
        })?;
        // Block exits export views for their following statements. A branch has
        // no such continuation: the if join rematerializes its surviving views.
        // Keep these exports out of the sibling branch and its return paths.
        self.pending_post_if_materializations = pending;
        Ok(typed)
    }

    /// Field views are lazy reads, so register them around the statement that
    /// creates them as well as its continuation. An assignment expression can
    /// use its new view later in the same statement, including inside a branch.
    /// Does NOT push/pop scopes — the `Block` arm owns those.
    fn block_stmts_with_drain(
        &mut self,
        stmts: &[StmtId],
        outer_span: Span,
    ) -> Result<Vec<StmtId>, CompilerFailure> {
        let mut typed_stmts: Vec<StmtId> = Vec::new();
        for (i, &stmt) in stmts.iter().enumerate() {
            let mut typed: Vec<StmtId> = self.infer_stmt(stmt)?.into_iter().collect();
            typed.extend(self.define_nested_functions_after(stmt)?);
            let pending = std::mem::take(&mut self.pending_post_if_materializations);
            if !pending.is_empty() {
                let mut tail = typed;
                tail.extend(self.block_stmts_with_drain(&stmts[i + 1..], outer_span)?);
                let tail_block = self
                    .typed_ast
                    .try_push_stmt(TypedStmt {
                        kind: TypedStmtKind::Block(tail),
                        span: outer_span,
                    })
                    .map_err(crate::typechecker::arena_failure)?;
                let wrapped = self.wrap_pending_materializations(tail_block, pending)?;
                typed_stmts.push(wrapped);
                break;
            }
            typed_stmts.extend(typed);
        }
        Ok(typed_stmts)
    }

    /// `ClassName.member = …` / `+= …` / `++` — resolved before the receiver is
    /// typed, because a bare class name is not a value and `infer_expr` would
    /// report that instead of the real problem. Every write form shares this one
    /// resolver so their diagnostics stay identical.
    pub(super) fn resolve_static_field_write(
        &mut self,
        receiver: ExprId,
        name: &Ident,
    ) -> Result<StaticWrite, CompilerFailure> {
        let ExprKind::Identifier(recv_ident) = &self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .kind
            .clone()
        else {
            return Ok(StaticWrite::NotClassName);
        };
        if self.scopes.get(&recv_ident.name).is_some()
            || self.top_symbols.contains_key(&recv_ident.name)
        {
            return Ok(StaticWrite::NotClassName);
        }
        let writes_variant = self
            .lookup_named_type(&recv_ident.name)
            .is_some_and(|sym| match &sym.kind {
                crate::TypeKind::NumberEnum { variants, .. } => {
                    variants.iter().any(|(variant, _)| *variant == name.name)
                }
                crate::TypeKind::StringEnum { variants, .. } => {
                    variants.iter().any(|(variant, _)| *variant == name.name)
                }
                _ => false,
            });
        if writes_variant {
            self.error_with_help(
                name.span,
                ts::read_only_property(&name.name),
                vec![format!(
                    "`{}` is a variant of enum `{}`",
                    name.name,
                    crate::lower_local_types::display_type_name(&recv_ident.name)
                )],
            );
            return Ok(StaticWrite::Rejected {
                receiver: recv_ident.clone(),
            });
        }
        let Some((class_name, class_mangled)) =
            self.lookup_named_type(&recv_ident.name).and_then(|sym| {
                matches!(sym.kind, crate::TypeKind::Class { .. })
                    .then(|| (recv_ident.name.clone(), sym.mangled_name.clone()))
            })
        else {
            return Ok(StaticWrite::NotClassName);
        };
        let receiver = recv_ident.clone();
        Ok(
            match self.class_static_in_chain(&class_mangled, &name.name) {
                Some((StaticResolution::Field(field), owner)) => {
                    // Privacy first: a caller that cannot see the member should hear
                    // that, not a readonly complaint about a member it can't name.
                    self.check_static_privacy(field.visibility, &owner, &class_name, name);
                    if field.readonly {
                        self.error_with_help(
                            name.span,
                            ts::read_only_property(&name.name),
                            vec![
                                format!(
                                    "cannot assign to static readonly field `{class_name}.{}`",
                                    name.name,
                                ),
                                format!(
                                    "drop `readonly` from the declaration to make `{}` writable",
                                    name.name
                                ),
                            ],
                        );
                        return Ok(StaticWrite::Rejected { receiver });
                    }
                    let target_class = self.inherited_static_field_target_class(
                        &class_mangled,
                        &owner,
                        &name.name,
                        &field.ty,
                        false,
                    );
                    self.note_rebindable_static(&field, &target_class, &name.name);
                    StaticWrite::Resolved {
                        mangled: crate::mangle::static_member(&target_class, &name.name),
                        class_mangled: target_class,
                        ty: field.ty,
                    }
                }
                Some((StaticResolution::Method(_, vis), owner)) => {
                    self.check_static_privacy(vis, &owner, &class_name, name);
                    self.error_with_help(
                        name.span,
                        format!(
                            "cannot assign to static method `{class_name}.{}`",
                            name.name
                        ),
                        vec![format!(
                            "static methods cannot be reassigned — call it: `{class_name}.{}(…)`",
                            name.name
                        )],
                    );
                    StaticWrite::Rejected { receiver }
                }
                None => {
                    self.report_missing_static(&class_name, &class_mangled, name);
                    StaticWrite::Rejected { receiver }
                }
            },
        )
    }

    /// Writing `A.x` can change `Sub.x` for any subclass `Sub` that inherits
    /// `x` from `A` and has not written its own slot yet. Invalidate narrowed
    /// views on those descendant static globals so stale narrowings don't
    /// survive a parent write.
    pub(super) fn invalidate_descendant_static_narrowings(
        &mut self,
        written_class: &crate::MangledName,
        member: &str,
        span: Span,
    ) {
        for mangled in self.descendant_static_globals(written_class.as_str(), member) {
            self.invalidate_for_reassignment(
                narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled)),
                span,
            );
        }
    }

    /// Mangled static globals of subclasses that inherit mutable `member` from
    /// `written_class` without shadowing it.
    pub(super) fn descendant_static_globals(
        &self,
        written_class: &str,
        member: &str,
    ) -> Vec<crate::MangledName> {
        let mut descendants: Vec<crate::MangledName> = Vec::new();
        for name in self.types.iter_names() {
            let Some(sym) = self.types.lookup(name) else {
                continue;
            };
            let crate::TypeKind::Class {
                extends: Some(extends),
                statics,
                static_fields,
                ..
            } = &sym.kind
            else {
                continue;
            };
            if statics.contains_key(member) || static_fields.contains_key(member) {
                continue;
            }
            let mut cursor = extends.parent.clone();
            let mut visited = std::collections::BTreeSet::from([sym.mangled_name.clone()]);
            while visited.insert(cursor.clone()) {
                if cursor.as_str() == written_class {
                    descendants.push(crate::mangle::static_member(&sym.mangled_name, member));
                    break;
                }
                let Some(ancestor) = self.class_by_mangled(&cursor) else {
                    break;
                };
                let crate::TypeKind::Class {
                    extends,
                    statics,
                    static_fields,
                    ..
                } = &ancestor.kind
                else {
                    break;
                };
                if statics.contains_key(member) || static_fields.contains_key(member) {
                    break;
                }
                match extends {
                    Some(next) => cursor = next.parent.clone(),
                    None => break,
                }
            }
        }
        descendants
    }

    /// If `written_global` is a class static field global (`Class#static#field`),
    /// returns the inherited static globals of subclasses inheriting that field.
    pub(super) fn descendant_static_globals_for_global(
        &self,
        written_global: &crate::MangledName,
    ) -> Vec<crate::MangledName> {
        let Some((class_prefix, escaped_member)) = written_global.as_str().rsplit_once("#static#")
        else {
            return Vec::new();
        };
        let member = crate::mangle::unescape_segment(escaped_member);
        self.descendant_static_globals(class_prefix, &member)
    }

    /// Read-modify-write against a module global — shared by module `let` and by
    /// a writable static field, which is the same global under a mangled key.
    /// The read half consults the narrowed view, so inside a guard it reads the
    /// shadow; the write still lands on the global. The narrowing is therefore
    /// dropped afterwards — leaving it live would make every later read in the
    /// guard return the pre-write shadow value.
    #[allow(clippy::too_many_arguments)]
    fn compound_assign_global(
        &mut self,
        ident: Ident,
        mangled: crate::MangledName,
        ty: Type,
        op: BinOp,
        op_span: Span,
        value: ExprId,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let lhs_path =
            narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled.clone()));
        let reads_never = self.reads_ruled_out_as_never(&lhs_path);
        let (synth_lhs, lhs_ty) = if let Some(view) = self.lookup_narrowed_view(&lhs_path) {
            let binding = view.binding.clone();
            let narrowed_ty = view.narrowed_ty.clone();
            let id = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::LocalNarrowRef {
                        binding,
                        path: lhs_path,
                    },
                    span: ident.span,
                    ty: narrowed_ty.clone(),
                })
                .map_err(crate::typechecker::arena_failure)?;
            (id, narrowed_ty)
        } else {
            let id = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::GlobalRef {
                        mangled: mangled.clone(),
                        name: ident.clone(),
                    },
                    span: ident.span,
                    ty: ty.clone(),
                })
                .map_err(crate::typechecker::arena_failure)?;
            (id, ty.clone())
        };
        let lhs_ty = if reads_never { Type::Never } else { lhs_ty };
        let (typed_value, value_ty) =
            self.infer_expr(value, compound_value_hint(op, &lhs_ty).as_ref())?;
        let (result_ty, kind) = self.check_compound_arith(
            op,
            (synth_lhs, &lhs_ty),
            (typed_value, &value_ty),
            op_span,
            span,
        )?;
        let check_ty = compound_result_target(&lhs_ty, &ty);
        if !matches!(result_ty, Type::Error)
            && !matches!(check_ty, Type::Error)
            && !assignable(&result_ty, check_ty, self.resolver())
        {
            let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
            self.error_type_mismatch(value_span, check_ty, &result_ty, vec![]);
        }
        let synth_binary = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span,
                ty: result_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        self.renarrow_global_after_write(&ident, &mangled, &ty, result_ty, None)?;
        Ok(TypedStmtKind::AssignGlobal {
            ident,
            mangled,
            target_ty: ty,
            value: synth_binary,
        })
    }

    /// Re-narrows a module-level `let` after a write to it — the global twin of
    /// [`Self::renarrow_local_after_write`], and deliberately the same rule, so
    /// `if (g !== null) { g = 5; g.toString() }` behaves the way the local
    /// spelling does.
    pub(super) fn renarrow_global_after_write(
        &mut self,
        ident: &Ident,
        mangled: &crate::MangledName,
        declared_ty: &Type,
        written_ty: Type,
        source: Option<ExprId>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if matches!(written_ty, Type::Error) {
            return Ok(());
        }
        let path = narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled.clone()));
        let written_ty = if self.evolving_binding_path(ident).is_some() {
            written_ty
        } else {
            self.assignment_narrowed_ty(declared_ty, written_ty)
        };
        // A rejected write narrows to nothing it wrote, as in TypeScript.
        if (written_ty == *declared_ty && self.evolving_binding_path(ident).is_none())
            || !assignable(&written_ty, declared_ty, self.resolver())
        {
            self.invalidate_for_reassignment(path, ident.span);
            return Ok(());
        }
        let evolving = self.evolving_assignment_type(ident, source)?;
        self.install_assignment_narrowing(path.clone(), ident.clone(), written_ty, ident.span)?;
        if let Some(evolving) = evolving {
            self.record_evolving_type(&path, evolving);
        }
        Ok(())
    }

    /// Poison for a rejected class-name write: the diagnostic is already
    /// reported, but the RHS still needs inferring so nested errors surface.
    fn poisoned_static_field_write(
        &mut self,
        receiver: Ident,
        recv_span: Span,
        name: &Ident,
        value: ExprId,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let typed_receiver = self
            .typed_ast
            .try_push_expr(crate::TypedExpr {
                kind: TypedExprKind::LocalRef {
                    ident: receiver,
                    boxed: false,
                },
                span: recv_span,
                ty: Type::Error,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let (typed_value, _) = self.infer_expr(value, None)?;
        Ok(TypedStmtKind::AssignField {
            receiver: typed_receiver,
            name: name.clone(),
            value: typed_value,
            private_name: None,
        })
    }

    pub(super) fn infer_assign_field(
        &mut self,
        receiver: ExprId,
        name: Ident,
        value: ExprId,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        match self.resolve_static_field_write(receiver, &name)? {
            StaticWrite::NotClassName => {}
            StaticWrite::Rejected { receiver } => {
                return self.poisoned_static_field_write(receiver, recv_span, &name, value);
            }
            StaticWrite::Resolved {
                class_mangled,
                mangled,
                ty,
            } => {
                let (typed_value, value_ty) = self.infer_expr(value, Some(&ty))?;
                if !assignable(&value_ty, &ty, self.resolver()) {
                    self.error_type_mismatch(value_span, &ty, &value_ty, vec![]);
                }
                self.invalidate_for_reassignment(
                    narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled.clone())),
                    name.span,
                );
                self.invalidate_descendant_static_narrowings(&class_mangled, &name.name, name.span);
                return Ok(TypedStmtKind::AssignGlobal {
                    ident: name,
                    mangled,
                    target_ty: ty,
                    value: typed_value,
                });
            }
        }
        let (typed_receiver, receiver_ty) = self.infer_expr(receiver, None)?;
        // Compute target path before RHS inference: write invalidates after the RHS
        // is evaluated so `obj.foo = obj.foo + 1` still reads the narrowed shadow.
        let target_path = self
            .expr_to_reference_path(
                self.typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?,
            )?
            .map(|mut p| {
                p.chain
                    .push(super::narrowing::PathElem::Field(name.name.clone()));
                p
            });
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, recv_span)?;
        // The value is still inferred, and its own diagnostics still surface: a
        // bad name or call in it is a second real problem the reader needs in the
        // same pass. So every rejecting arm that can name the field's write type
        // passes it — without a hint a tuple, object, or empty-array literal is
        // inferred at the wrong shape and blames itself for the receiver's fault.
        let placeholder =
            |inferer: &mut Self, ty_hint: Option<&Type>| -> Result<_, CompilerFailure> {
                let (typed_value, _) = inferer.infer_expr(value, ty_hint)?;
                Ok(TypedStmtKind::AssignField {
                    receiver: typed_receiver,
                    name: name.clone(),
                    value: typed_value,
                    private_name: None,
                })
            };
        let result = if let Type::ClassRef { mangled, args, .. } = receiver_ty.peel() {
            let mangled = mangled.clone();
            let class_args = args.clone();
            if let Some((field, decl_mangled)) =
                self.class_field_visible(&mangled, &class_args, &name.name)
            {
                let getter = self.class_getter(&mangled, &class_args, &name.name);
                let setter = self.class_setter(&mangled, &class_args, &name.name);
                // The write type: a setter's parameter type (independent of the
                // getter's read type), else the data field's type.
                let field_ty = if getter.is_some() || setter.is_some() {
                    // An accessor is writable iff it has a setter — the `readonly`
                    // ctor-only rule applies to data fields, not accessors.
                    if let Some(write_ty) = setter {
                        write_ty
                    } else {
                        self.error_with_help(
                            name.span,
                            ts::read_only_property(&name.name),
                            vec![
                                format!(
                                    "cannot assign to read-only accessor `{}` on `{}`",
                                    name.name, receiver_ty,
                                ),
                                format!("add a `set {}(v: T)` accessor to write it", name.name),
                            ],
                        );
                        Type::Error
                    }
                } else {
                    if field.readonly && !self.readonly_write_allowed(receiver, &decl_mangled)? {
                        self.error_with_help(
                            name.span,
                            ts::read_only_property(&name.name),
                            vec![
                                format!(
                                    "cannot assign to readonly field `{}` on `{}`",
                                    name.name, receiver_ty,
                                ),
                                "a `readonly` field is writable only in the constructor of its \
                                 declaring class"
                                    .to_string(),
                            ],
                        );
                    }
                    if field.optional {
                        crate::ObjectField::widen_optional(field.optional, field.ty.clone())
                    } else {
                        field.ty.clone()
                    }
                };
                let (typed_value, value_ty, reported) =
                    self.infer_assigned_value(value, Some(&field_ty))?;
                let value_ty = self.absorb_into_declared(Some(&field_ty), typed_value, value_ty)?;
                if !reported && !assignable(&value_ty, &field_ty, self.resolver()) {
                    let help = self.render_help_list(self.type_mismatch_help(&field_ty, &value_ty));
                    self.error_type_mismatch(value_span, &field_ty, &value_ty, help);
                }
                TypedStmtKind::AssignField {
                    receiver: typed_receiver,
                    name: name.clone(),
                    value: typed_value,
                    private_name: None,
                }
            } else {
                if !self.try_report_method_assignment(name.span, &receiver_ty, &name.name) {
                    self.report_missing_field(name.span, &receiver_ty, &name.name);
                }
                placeholder(self, None)?
            }
        } else if crate::typechecker::rules::array_writes::rejects_named_write(
            &receiver_ty,
            &name.name,
        ) {
            // The shared typed-tree rule reports the restriction for both front ends.
            placeholder(self, None)?
        } else if self.try_report_method_assignment(name.span, &receiver_ty, &name.name) {
            // Every non-class receiver whose member is a method: an interface
            // surfaces it as a readonly property of function type, a structural
            // one as no field at all, and neither says the member is a method.
            // The RHS gets no hint — hinting the method's own signature adds a
            // second error blaming the value for not being that function.
            placeholder(self, None)?
        } else if let Some((prop_sig, _, _, _)) = self.find_property(&receiver_ty, &name.name) {
            if prop_sig.readonly {
                self.error_with_help(
                    name.span,
                    ts::read_only_property(&name.name),
                    vec![format!(
                        "cannot assign to readonly property `{}` on `{}`",
                        name.name, receiver_ty,
                    )],
                );
                placeholder(self, Some(&prop_sig.ty))?
            } else {
                // Optional property widens to `T | null` on the write side.
                let field_ty = if prop_sig.optional {
                    Type::union(vec![prop_sig.ty.clone(), Type::Undefined])
                } else {
                    prop_sig.ty.clone()
                };
                let (typed_value, value_ty, reported) =
                    self.infer_assigned_value(value, Some(&field_ty))?;
                let value_ty = self.absorb_into_declared(Some(&field_ty), typed_value, value_ty)?;
                if !reported && !assignable(&value_ty, &field_ty, self.resolver()) {
                    let help = self.render_help_list(self.type_mismatch_help(&field_ty, &value_ty));
                    self.error_type_mismatch(value_span, &field_ty, &value_ty, help);
                }
                TypedStmtKind::AssignField {
                    receiver: typed_receiver,
                    name: name.clone(),
                    value: typed_value,
                    private_name: None,
                }
            }
        } else if matches!(receiver_ty, Type::Error) {
            placeholder(self, None)?
        } else if let Some(fields) = self.assignment_target_fields(&receiver_ty) {
            let field_lookup = fields.get(&name.name).cloned().or_else(|| {
                self.resolver()
                    .index_for_name(&receiver_ty, &name.name)
                    .map(|i| crate::ObjectField {
                        ty: *i.value,
                        optional: false,
                        readonly: i.readonly,
                        method: false,
                    })
            });
            if let Some(field) = field_lookup {
                if field.readonly {
                    self.error_with_help(
                        name.span,
                        ts::read_only_property(&name.name),
                        vec![format!(
                            "cannot assign to readonly property `{}` on `{}`",
                            name.name, receiver_ty,
                        )],
                    );
                }
                // Optional field widens to `T | null` on the write side.
                let field_ty = if field.optional {
                    crate::ObjectField::widen_optional(field.optional, field.ty.clone())
                } else {
                    field.ty.clone()
                };
                let (typed_value, value_ty, reported) =
                    self.infer_assigned_value(value, Some(&field_ty))?;
                let value_ty = self.absorb_into_declared(Some(&field_ty), typed_value, value_ty)?;
                if !reported && !assignable(&value_ty, &field_ty, self.resolver()) {
                    let help = self.render_help_list(self.type_mismatch_help(&field_ty, &value_ty));
                    self.error_type_mismatch(value_span, &field_ty, &value_ty, help);
                }
                TypedStmtKind::AssignField {
                    receiver: typed_receiver,
                    name: name.clone(),
                    value: typed_value,
                    private_name: None,
                }
            } else {
                let help = vec![self.format_definition(&receiver_ty)];
                self.error_with_help(
                    name.span,
                    self.property_does_not_exist(&receiver_ty, &name.name),
                    help,
                );
                placeholder(self, None)?
            }
        } else {
            let recv_path = self.expr_to_reference_path(
                self.typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?,
            )?;
            self.report_unassignable_field_target(
                recv_span,
                &name,
                &receiver_ty,
                recv_path.as_ref(),
                None,
            );
            let target_ty = self.write_target_ty(&receiver_ty, &name.name);
            placeholder(self, target_ty.as_ref())?
        };
        if self.property_access_may_run_code(&receiver_ty, &name.name) {
            self.invalidate_globals_after_call(name.span);
        }
        if let Some(path) = target_path {
            self.invalidate_for_write(path.clone(), name.span);
            if let TypedStmtKind::AssignField { value, .. } = &result {
                self.narrow_field_after_write(path, typed_receiver, &receiver_ty, &name, *value)?;
            }
        }
        Ok(result)
    }

    fn narrow_field_after_write(
        &mut self,
        path: narrowing::ReferencePath,
        receiver: ExprId,
        receiver_ty: &Type,
        name: &Ident,
        value: ExprId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let kind = TypedExprKind::FieldAccess {
            receiver,
            name: name.clone(),
            private_name: None,
        };
        if self.kind_to_reference_path(&kind)?.is_none()
            || self.path_root_is_captured_mutator(&path)
        {
            return Ok(());
        }
        let Some(declared) = self.write_target_ty(receiver_ty, &name.name) else {
            return Ok(());
        };
        let written = self
            .typed_ast
            .try_expr(value)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        if matches!(written, Type::Error) || !assignable(&written, &declared, self.resolver()) {
            return Ok(());
        }
        let written = self.assigned_flow_type(&declared, true, value, written)?;
        let narrowed_ty = self.assignment_narrowed_ty(&declared, written);
        if narrowed_ty == declared {
            return Ok(());
        }
        let source = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span: name.span,
                ty: declared,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let view = narrowing::NarrowedView {
            evolving: None,
            narrowed_ty,
            facts: narrowing::TypeFacts::EMPTY,
            excluded_literals: Default::default(),
            binding: self.mint_narrow_binding(name.span)?,
            source,
        };
        self.install_joined_narrowings([(path, view)].into_iter().collect(), name.span)?;
        Ok(())
    }

    /// A write through a key that names a declared field (`o[key] = v` after
    /// `const key = "a"`) narrows that field as `o.a = v` does.
    fn narrow_keyed_field_after_write(
        &mut self,
        receiver: ExprId,
        index: ExprId,
        receiver_ty: &Type,
        value: ExprId,
        span: Span,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let kind = TypedExprKind::IndexAccess { receiver, index };
        let Some(path) = self.kind_to_reference_path(&kind)? else {
            return Ok(());
        };
        let Some(narrowing::PathElem::Field(name)) = path.chain.last() else {
            return Ok(());
        };
        let name = Ident {
            name: name.clone(),
            span,
        };
        self.narrow_field_after_write(path, receiver, receiver_ty, &name, value)
    }

    pub(super) fn infer_assign_index(
        &mut self,
        receiver: ExprId,
        index: ExprId,
        value: ExprId,
        _span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        let evolving = self.evolving_array_receiver(receiver)?;
        let (typed_receiver, receiver_ty) = self.infer_array_operation_receiver(receiver)?;
        if self.is_generic_index_receiver(&receiver_ty) {
            let inferred = self.infer_generic_index_write(
                typed_receiver,
                receiver_ty,
                index,
                value,
                recv_span,
            )?;
            self.invalidate_globals_after_call(recv_span);
            return Ok(inferred);
        }
        let (mut typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, recv_span)?;
        let evolving = evolving.filter(|_| super::evolving::array_element(&receiver_ty).is_some());
        let object = receiver_ty.is_structural_object()
            || matches!(receiver_ty.peel(), Type::ClassRef { .. });
        let (typed_index, key_ty) = if object {
            self.infer_object_key(index)?
        } else {
            self.infer_numeric_index(index)?
        };
        let index_span = self.ast.try_expr(index).map_err(super::arena_failure)?.span;
        let targets = if object
            && super::utility_types::holds_type_parameter(&key_ty)
            && !self.has_index_signature(&receiver_ty)
        {
            // `u[k] = v` with `K extends keyof User` writes tsc's `User[K]`.
            if self.fits_generic_key(&receiver_ty, &key_ty, index_span) {
                let keys = self.apparent_type(&key_ty);
                self.report_readonly_keys(&receiver_ty, &keys, index_span);
                vec![Type::indexed_access(receiver_ty.clone(), key_ty.clone())]
            } else {
                vec![Type::Error]
            }
        } else if object {
            self.object_index_write_targets(&receiver_ty, &key_ty, index_span)
        } else {
            vec![self.indexed_write_elem_ty(&receiver_ty, recv_span, recv_span)]
        };
        let mut elem_ty = self.common_index_write_type(&targets);
        // A write through `User[K]` takes the bound's property as its context.
        let context = super::assignable::write_context(&elem_ty, self.resolver());
        let hint = (evolving.is_none() && !matches!(elem_ty, Type::Never))
            .then_some(context.as_ref())
            .flatten();
        let (typed_value, value_ty, reported) = self.infer_assigned_value(value, hint)?;
        let value_ty = self.absorb_into_declared(hint, typed_value, value_ty)?;
        if evolving.is_none()
            && !reported
            && !matches!(value_ty, Type::Error)
            && let Some(target) = targets.iter().find(|target| {
                !matches!(target, Type::Error) && !self.fits_index_write(&value_ty, target)
            })
        {
            let help = self.render_help_list(self.type_mismatch_help(target, &value_ty));
            self.error_type_mismatch(value_span, target, &value_ty, help);
        }
        let current_element = evolving
            .as_ref()
            .and_then(|name| self.evolving_array_element(name));
        if evolving.is_some() {
            let added = widen_literal_members(value_ty.clone());
            elem_ty = Type::union(vec![
                elem_ty,
                current_element.clone().unwrap_or(Type::Never),
                added,
            ]);
            let grown = Type::Array(Box::new(elem_ty.clone()));
            typed_receiver = self.push_synthetic_expr(
                TypedExprKind::Cast {
                    value: typed_receiver,
                    target_ty: grown.clone(),
                    check: None,
                },
                grown,
                recv_span,
            )?;
        }
        if object {
            self.invalidate_globals_after_call(index_span);
        }
        self.invalidate_index_write(typed_receiver, typed_index, index_span)?;
        self.narrow_keyed_field_after_write(
            typed_receiver,
            typed_index,
            &receiver_ty,
            typed_value,
            index_span,
        )?;
        if let Some(name) = evolving.filter(|_| current_element.is_some()) {
            let added = widen_literal_members(value_ty);
            let element = Type::union(vec![current_element.unwrap_or(Type::Never), added]);
            self.record_evolving_array_growth(&name, Type::Array(Box::new(element)))?;
        }
        Ok(TypedStmtKind::AssignIndex {
            receiver: typed_receiver,
            index: typed_index,
            value: typed_value,
            elem_ty,
        })
    }

    /// Report a write through `receiver[keys]` where some key names a
    /// property some member of `receiver` does not let one write: a
    /// `readonly` field or property, or a getter without a setter (tsc's
    /// TS2540). Reports once per write.
    fn report_readonly_keys(&mut self, receiver: &Type, keys: &Type, span: Span) {
        let receivers = super::utility_types::members(receiver);
        for key in super::utility_types::members(keys) {
            let Type::StringLiteral(name) = key.peel() else {
                continue;
            };
            let readonly = receivers.iter().any(|member| {
                self.union_member_field_write(member, name)
                    .is_some_and(|write| !write.writable)
            });
            if readonly {
                self.error_with_help(
                    span,
                    ts::read_only_property(name),
                    vec![format!("cannot assign to readonly property `{name}`")],
                );
                return;
            }
        }
    }

    /// Whether `value_ty` may be written where an index write stores
    /// `target`: assignable to it, or, for `T[K]`, to the declared bound's
    /// property, as tsc writes it.
    fn fits_index_write(&self, value_ty: &Type, target: &Type) -> bool {
        assignable(value_ty, target, self.resolver())
            || super::assignable::fits_bound_property_write(value_ty, target, self.resolver())
    }

    /// `o[k] = v` on a type parameter `T`: `v` must fit tsc's `T[K]`, and the
    /// run time writes the property by name on the erased object.
    fn infer_generic_index_write(
        &mut self,
        typed_receiver: ExprId,
        receiver_ty: Type,
        index: ExprId,
        value: ExprId,
        recv_span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        let through_readonly = matches!(
            super::utility_types::deferred_application(receiver_ty.peel()),
            Some((super::utility_types::Utility::Readonly, _))
        );
        if through_readonly {
            self.error_with_help(
                recv_span,
                ts::read_only_index_signature(&receiver_ty),
                vec![format!(
                    "cannot assign through `{receiver_ty}`, which only permits reading"
                )],
            );
        }
        let key = self.generic_index_key(&receiver_ty, index)?;
        let generic_receiver = super::expr::generic_receiver(&receiver_ty).clone();
        // A literal key writes the bound's property, which may be `readonly`
        // (`t["a"] = 5` with `T extends { readonly a: number }`).
        if let Some((_, key_ty)) = &key
            && !through_readonly
            && !super::utility_types::holds_type_parameter(key_ty)
        {
            let bound = self.apparent_type(&generic_receiver);
            let index_span = self.ast.try_expr(index).map_err(super::arena_failure)?.span;
            self.report_readonly_keys(&bound, key_ty, index_span);
        }
        let target = match &key {
            Some((_, key_ty)) => Type::indexed_access(generic_receiver, key_ty.clone()),
            None => Type::Error,
        };
        let context = super::assignable::write_context(&target, self.resolver());
        let (typed_value, value_ty, reported) =
            self.infer_assigned_value(value, context.as_ref())?;
        if !reported
            && !matches!(value_ty, Type::Error)
            && !self.fits_index_write(&value_ty, &target)
        {
            self.error_type_mismatch(value_span, &target, &value_ty, vec![]);
        }
        let Some((typed_index, _)) = key else {
            return Ok(TypedStmtKind::Expr(typed_value));
        };
        Ok(TypedStmtKind::AssignIndex {
            receiver: typed_receiver,
            index: typed_index,
            value: typed_value,
            elem_ty: target,
        })
    }

    /// The element type a write through `receiver_ty[i]` stores, or `Type::Error`
    /// after reporting why the receiver cannot be written through. Shared by plain,
    /// compound, and postfix index writes so all three reject the same receivers.
    /// `fallback_span` is where a receiver of the wrong kind altogether is reported.
    pub(super) fn indexed_write_elem_ty(
        &mut self,
        receiver_ty: &Type,
        recv_span: Span,
        fallback_span: Span,
    ) -> Type {
        if receiver_ty.is_readonly_array() {
            let copy_help = if matches!(receiver_ty.peel(), Type::Tuple(_)) {
                "reconstruct the tuple with the updated element"
            } else {
                "copy it first (`[...xs]` or `xs.slice()`) and write to the copy, \
                 or drop `readonly` from the declared type"
            };
            self.error_with_help(
                recv_span,
                ts::read_only_index_signature(receiver_ty),
                vec![
                    format!("cannot assign to an element of `{receiver_ty}`"),
                    "a `readonly` array or tuple only permits reading".to_string(),
                    copy_help.to_string(),
                ],
            );
            return Type::Error;
        }
        // `RegExpMatchArray` extends `Array<string>` in tsc. Its elements live in
        // an ordinary array, so the write is an array store.
        if receiver_ty.is_regexp_match_array() {
            return Type::String;
        }
        // Peel to match the read path: an alias of an array or `Uint8Array` is
        // assignable on the same terms as the type it names.
        match receiver_ty.peel() {
            Type::Array(elem) => (**elem).clone(),
            // codegen truncates RHS to the low 8 bits for storage in `$rawUint8Array`.
            Type::Uint8Array => Type::Number,
            Type::Tuple(_) => {
                self.error_with_help(
                    recv_span,
                    "indexed write on tuple not supported".to_string(),
                    vec![
                        "tuples are read-only; reconstruct the tuple with the updated element"
                            .to_string(),
                    ],
                );
                Type::Error
            }
            Type::Error => Type::Error,
            _ => {
                let help = vec![self.format_definition(receiver_ty)];
                let sentence = receiver_ty
                    .is_string_shaped()
                    .then(|| ts::read_only_index_signature("String"));
                self.error_with_fact(
                    fallback_span,
                    sentence,
                    format!("cannot assign to index of `{receiver_ty}`"),
                    help,
                );
                Type::Error
            }
        }
    }

    pub(super) fn pattern_binding_storage_type(
        &self,
        value: ExprId,
        declared: Type,
    ) -> Result<Type, CompilerFailure> {
        let Some((source, element)) = self.pattern_binding_source(value)? else {
            return Ok(declared);
        };
        Ok(self.pattern_source_view(source, &element)?.map_or_else(
            || declared.clone(),
            |view| self.initializer_narrowed_ty(&declared, view),
        ))
    }

    pub(super) fn pattern_binding_flow_type(
        &self,
        value: ExprId,
    ) -> Result<Option<Type>, CompilerFailure> {
        use narrowing::{LiteralValue, PathElem};
        let Some((source, element)) = self.pattern_binding_source(value)? else {
            return Ok(None);
        };
        if let Some(narrowed) = self.pattern_source_view(source, &element)? {
            return Ok(Some(narrowed));
        }
        Ok(match element {
            // Destructuring snapshots a getter's result; its declared read type
            // is usable even though repeated getter reads cannot be narrowed.
            PathElem::Field(field) => self.narrow_source_field_ty(&source.ty, &field),
            PathElem::Index(LiteralValue::Number(index)) => {
                Self::pattern_index_flow_type(&source.ty, index.0 as usize)
            }
            _ => None,
        })
    }

    /// Whether `value` reads a field or element of a destructured parameter.
    fn reads_pattern_parameter(&self, value: ExprId) -> Result<bool, CompilerFailure> {
        let (ExprKind::FieldAccess { receiver, .. } | ExprKind::IndexAccess { receiver, .. }) =
            &self.ast.try_expr(value).map_err(super::arena_failure)?.kind
        else {
            return Ok(false);
        };
        Ok(matches!(
            &self.ast.try_expr(*receiver).map_err(super::arena_failure)?.kind,
            ExprKind::Identifier(source) if crate::lower_patterns::is_pattern_param(&source.name)
        ))
    }

    fn pattern_binding_source(
        &self,
        value: ExprId,
    ) -> Result<Option<(&TypedExpr, narrowing::PathElem)>, CompilerFailure> {
        use narrowing::{LiteralValue, PathElem};
        let (receiver, element) =
            match &self.ast.try_expr(value).map_err(super::arena_failure)?.kind {
                ExprKind::FieldAccess { receiver, name } => {
                    (*receiver, PathElem::Field(name.name.clone()))
                }
                ExprKind::IndexAccess { receiver, index } => {
                    let ExprKind::Number(index) = self
                        .ast
                        .try_expr(*index)
                        .map_err(super::arena_failure)?
                        .kind
                    else {
                        return Ok(None);
                    };
                    (
                        *receiver,
                        PathElem::Index(LiteralValue::Number(crate::types::LiteralF64(index))),
                    )
                }
                _ => return Ok(None),
            };
        let ExprKind::Identifier(source) = &self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .kind
        else {
            return Ok(None);
        };
        let source = self
            .typed_ast
            .try_expr(*match self.pattern_sources.get(&source.name) {
                Some(value) => value,
                None => return Ok(None),
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok(Some((source, element)))
    }

    fn pattern_source_view(
        &self,
        source: &TypedExpr,
        element: &narrowing::PathElem,
    ) -> Result<Option<Type>, crate::compiler_error::CompilerFailure> {
        if let narrowing::PathElem::Field(field) = element
            && self.type_has_getter(&source.ty, field)
        {
            return Ok(None);
        }
        let Some(mut path) = self.expr_to_reference_path(source)? else {
            return Ok(None);
        };
        path.chain.push(element.clone());
        Ok(self
            .lookup_narrowed_view(&path)
            .map(|view| view.narrowed_ty.clone()))
    }

    /// What a pattern's slot at `index` reads from `source`: a slot past a
    /// tuple's end reads `undefined`.
    pub(super) fn pattern_index_flow_type(source: &Type, index: usize) -> Option<Type> {
        match source.peel() {
            Type::Tuple(elems) => Some(elems.element_at(index).unwrap_or(Type::Undefined)),
            Type::Array(elem) => Some((**elem).clone()),
            Type::Union(members) => members
                .iter()
                .map(|member| Self::pattern_index_flow_type(member, index))
                .collect::<Option<Vec<_>>>()
                .map(Type::union),
            _ => None,
        }
    }

    /// Records the narrowings that hold here as a way out of the innermost
    /// loop or `switch`, as a `break` here leaves it.
    pub(super) fn record_break_exit(&mut self) {
        let Some(base) = self.pending_joins.last().map(|target| target.narrow_depth) else {
            return;
        };
        let (env, _) = self.snapshot_active_narrowings(0);
        let (_, assigned) = self.snapshot_active_narrowings(base);
        if let Some(target) = self.pending_joins.last_mut() {
            target.breaks.push((env, assigned));
        }
    }

    /// Keep the declared storage type while a union initializer establishes its
    /// current member. Non-union annotations still define the object's surface.
    fn narrow_local_initializer(
        &mut self,
        name: &Ident,
        declared: &Type,
        value: Type,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.evolving_bindings.contains(&name.span) {
            return self.narrow_evolving_binding(name, value);
        }
        if !initializer_may_narrow(declared, &value) {
            return Ok(());
        }
        let scope = self
            .scopes
            .get(&name.name)
            .ok_or_else(|| super::inference_failure("binding just inserted"))?
            .decl_scope;
        let path = narrowing::ReferencePath::root(narrowing::BindingId::Local {
            name: name.name.clone(),
            decl_scope: scope,
        });
        if self.path_root_is_captured_mutator(&path) {
            return Ok(());
        }
        let narrowed = self.initializer_narrowed_ty(declared, value);
        self.renarrow_local_after_write(name, scope, declared, narrowed, None)?;
        Ok(())
    }

    /// Re-narrows a local after a write to it. A value whose type *differs* from
    /// the declared one installs a fresh narrowing — callers have already checked
    /// assignability, so differing means narrower — and the returned type tells
    /// codegen to materialize a shadow Wasm local for it. Anything else, the
    /// declared type itself included, kills whatever a guard installed: the binding
    /// no longer holds the value that guard tested.
    fn renarrow_local_after_write(
        &mut self,
        target: &Ident,
        decl_scope: narrowing::ScopeId,
        declared_ty: &Type,
        written_ty: Type,
        source: Option<ExprId>,
    ) -> Result<Option<Type>, crate::compiler_error::CompilerFailure> {
        // A poisoned RHS leaves the narrowing exactly as it was: the diagnostic for
        // whatever went wrong upstream already stands, and adding "re-narrow after
        // the reassignment" on top of it points at an edit that fixes nothing.
        if matches!(written_ty, Type::Error) {
            return Ok(None);
        }
        let path = narrowing::ReferencePath::root(narrowing::BindingId::Local {
            name: target.name.clone(),
            decl_scope,
        });
        let written_ty = if self.evolving_binding_path(target).is_some() {
            written_ty
        } else {
            self.assignment_narrowed_ty(declared_ty, written_ty)
        };
        // A rejected write narrows to nothing it wrote, as in TypeScript.
        if (written_ty == *declared_ty && self.evolving_binding_path(target).is_none())
            || !assignable(&written_ty, declared_ty, self.resolver())
        {
            self.invalidate_for_reassignment(path, target.span);
            return Ok(None);
        }
        let evolving = self.evolving_assignment_type(target, source)?;
        self.install_assignment_narrowing(
            path.clone(),
            target.clone(),
            written_ty.clone(),
            target.span,
        )?;
        if let Some(evolving) = evolving {
            self.record_evolving_type(&path, evolving);
        }
        Ok(Some(written_ty))
    }

    /// Infer an assigned value against its target's type, and whether that
    /// reported an error. The caller still checks assignability, since
    /// `infer_expr` skips hints holding type variables, but an error already
    /// reported covers the value.
    fn infer_assigned_value(
        &mut self,
        value: ExprId,
        target_ty: Option<&Type>,
    ) -> Result<(ExprId, Type, bool), CompilerFailure> {
        let errors_before = self.error_count();
        // An assignment has its value's type, literal types included, as in
        // TypeScript: `(x = 10)` is `10`. What the target narrows to is
        // `assigned_flow_type`'s answer.
        let (typed_value, value_ty) = self.infer_expr_keeping_literals(value, target_ty, true)?;
        Ok((typed_value, value_ty, self.error_count() > errors_before))
    }

    pub(super) fn infer_assign(
        &mut self,
        target: Ident,
        value: ExprId,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        if let Some(entry) = self.visible_local(&target.name).cloned() {
            if entry.is_const {
                self.report_const_local_write(&target, &entry);
            }
            let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
            // Reassigning a const is already an error. Hinting the declared type would
            // stack a second `expected X, got Y` on top of it — and now always would,
            // since an unannotated const's type is its own initializer's literal, which
            // no new value can match. Infer unhinted; nested errors still surface.
            // Paired with the `is_const` guard on the re-check below: both must stay.
            let hint = (!entry.is_const && self.evolving_binding_path(&target).is_none())
                .then(|| entry.write_type().clone());
            let (typed_value, value_ty, reported) =
                self.infer_assigned_value(value, hint.as_ref())?;
            let maybe_missing_storage = entry.maybe_missing_storage();
            let can_hold =
                entry.can_hold_missing_read(self.captured_locals.contains(&entry.decl_span));
            // An unannotated local holding a maybe-missing read takes another
            // one as it is.
            let absorbed = if maybe_missing_storage.is_some() {
                if self.absorb_missing(typed_value)? {
                    self.hold_assigned_read(&target.name, entry.decl_span, typed_value)?;
                }
                false
            } else {
                // A local that can't hold a read keeps no flag, so it takes
                // any read as maybe `undefined`.
                !entry.is_const && self.absorb_missing_into(typed_value, entry.write_type())?
            };
            // A local whose type names `undefined` takes a missing read. It
            // reads as `T` from here, as tsc narrows it, holding the read maybe
            // missing; one that can't hold it reads as maybe `undefined`.
            let holds_missing = absorbed && can_hold;
            let value_ty = if holds_missing {
                self.hold_assigned_read(&target.name, entry.decl_span, typed_value)?;
                value_ty
            } else if absorbed {
                Type::union(vec![value_ty, Type::Undefined])
            } else {
                value_ty
            };
            if entry.requires_assignment
                && let Some(env) = self.narrow_scopes.last_mut()
            {
                env.definitely_assigned
                    .insert(narrowing::ReferencePath::root(
                        narrowing::BindingId::Local {
                            name: target.name.clone(),
                            decl_scope: entry.decl_scope,
                        },
                    ));
            }
            if !entry.is_const
                && !reported
                && !assignable(&value_ty, entry.write_type(), self.resolver())
            {
                self.error_type_mismatch(value_span, entry.write_type(), &value_ty, vec![]);
            }
            self.scopes.reset_parameter_read_type(&target.name);
            let annotated = self.is_local_annotated(&target.name);
            let flow_ty =
                self.assigned_flow_type(entry.write_type(), annotated, typed_value, value_ty)?;
            let narrowed_shadow_ty = self.renarrow_local_after_write(
                &target,
                entry.decl_scope,
                entry.write_type(),
                flow_ty,
                Some(value),
            )?;
            if maybe_missing_storage.is_some() {
                self.typed_ast.widened_bindings.insert(target.span);
            }
            let target_ty = maybe_missing_storage.unwrap_or_else(|| entry.storage_type().clone());
            return Ok(TypedStmtKind::AssignLocal {
                ident: target,
                target_ty,
                value: typed_value,
                boxed: false,
                narrowed_shadow_ty,
            });
        }
        let visible = self.top_symbol_visible(&target.name, target.span)?;
        let global = self.top_symbols.get(&target.name).filter(|_| visible);
        Ok(if let Some(entry) = global {
            let kind_clone = entry.kind.clone();
            let prev_span = entry.declaration_span;
            let mangled = entry.mangled_name.clone();
            if self.imported_values.contains(&target.name) {
                return self.rejected_import_write(target, mangled, prev_span, value);
            }
            match kind_clone {
                ValueKind::Let { ty, .. } => {
                    let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
                    let hint = self.evolving_binding_path(&target).is_none().then_some(&ty);
                    let (typed_value, value_ty, reported) =
                        self.infer_assigned_value(value, hint)?;
                    let value_ty = self.absorb_into_declared(hint, typed_value, value_ty)?;
                    if !reported && !assignable(&value_ty, &ty, self.resolver()) {
                        self.error_type_mismatch(value_span, &ty, &value_ty, vec![]);
                    }
                    let annotated = self.is_global_annotated(&mangled);
                    let flow_ty = self.assigned_flow_type(&ty, annotated, typed_value, value_ty)?;
                    self.renarrow_global_after_write(&target, &mangled, &ty, flow_ty, Some(value))?;
                    TypedStmtKind::AssignGlobal {
                        ident: target,
                        mangled,
                        target_ty: ty,
                        value: typed_value,
                    }
                }
                ValueKind::Const { ty, .. } => {
                    self.diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        span: target.span,
                        message: ts::cannot_assign_to_constant(&target.name),
                        help: vec![format!(
                            "declare with `let` if reassignment is required: `let {} = …;`",
                            target.name
                        )],
                        notes: vec![(prev_span, "declared as `const` here".to_string())],
                    });
                    // Infer RHS so nested errors surface; the diagnostic blocks compilation.
                    // Unhinted, as in the block-scoped case above: the declared type is
                    // the initializer's literal, so hinting it would add a redundant
                    // `expected X, got Y` beneath the reassignment error.
                    let (typed_value, _) = self.infer_expr(value, None)?;
                    TypedStmtKind::AssignGlobal {
                        ident: target,
                        mangled,
                        target_ty: ty,
                        value: typed_value,
                    }
                }
                ValueKind::Function { .. } => {
                    self.error_with_help(
                        target.span,
                        ts::cannot_assign_to_function(&target.name),
                        vec![
                            "top-level functions are immutable; declare a `let f = …` binding \
                             to reassign"
                                .to_string(),
                        ],
                    );
                    let (typed_value, _) = self.infer_expr(value, None)?;
                    TypedStmtKind::AssignGlobal {
                        ident: target,
                        mangled,
                        target_ty: Type::Error,
                        value: typed_value,
                    }
                }
            }
        } else {
            self.report_unresolved_target(&target.name, target.span);
            let (typed_value, _) = self.infer_expr(value, None)?;
            // Placeholder; downstream Type::Error suppression handles cascades.
            TypedStmtKind::AssignLocal {
                ident: target,
                target_ty: Type::Error,
                value: typed_value,
                boxed: false,
                narrowed_shadow_ty: None,
            }
        })
    }

    /// Report a write to an imported binding and type its value on its own,
    /// so the value's errors still surface.
    fn rejected_import_write(
        &mut self,
        target: Ident,
        mangled: crate::MangledName,
        import_span: Span,
        value: ExprId,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        self.report_import_write(&target, import_span);
        let (typed_value, _) = self.infer_expr(value, None)?;
        Ok(TypedStmtKind::AssignGlobal {
            ident: target,
            mangled,
            target_ty: Type::Error,
            value: typed_value,
        })
    }

    /// `x += y` lowers to `x = x + y`; the synthesized LHS reads through any active
    /// narrowing so the binary type rule sees the narrowed view.
    pub(super) fn infer_compound_assign(
        &mut self,
        target: Ident,
        op: BinOp,
        op_span: Span,
        value: ExprId,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        if let Some(entry) = self.visible_local(&target.name).cloned() {
            self.report_unassigned_local_read(&target, target.span);
            if entry.is_const {
                self.report_const_local_write(&target, &entry);
            }
            let target_ty = entry.read_type().clone();
            let lhs_path =
                super::narrowing::ReferencePath::root(super::narrowing::BindingId::Local {
                    name: target.name.clone(),
                    decl_scope: entry.decl_scope,
                });
            let reads_never = self.reads_ruled_out_as_never(&lhs_path);
            let (synth_lhs, lhs_ty) = if let Some(view) = self.lookup_narrowed_view(&lhs_path) {
                let binding = view.binding.clone();
                let narrowed_ty = view.narrowed_ty.clone();
                // A narrowing never proves a maybe-missing local present, so
                // the read is the local itself, which codegen checks.
                let kind = if entry.missing_read.is_some() {
                    TypedExprKind::LocalRef {
                        ident: target.clone(),
                        boxed: false,
                    }
                } else {
                    TypedExprKind::LocalNarrowRef {
                        binding,
                        path: lhs_path,
                    }
                };
                let id = self
                    .typed_ast
                    .try_push_expr(TypedExpr {
                        kind,
                        span: target.span,
                        ty: narrowed_ty.clone(),
                    })
                    .map_err(crate::typechecker::arena_failure)?;
                (id, narrowed_ty)
            } else {
                let kind =
                    self.local_storage_read(target.clone(), entry.storage_type(), &target_ty)?;
                let id = self
                    .typed_ast
                    .try_push_expr(TypedExpr {
                        kind,
                        span: target.span,
                        ty: target_ty.clone(),
                    })
                    .map_err(crate::typechecker::arena_failure)?;
                (id, target_ty.clone())
            };
            let lhs_ty = if reads_never { Type::Never } else { lhs_ty };
            let (typed_value, value_ty) =
                self.infer_expr(value, compound_value_hint(op, &lhs_ty).as_ref())?;
            let (result_ty, kind) = self.check_compound_arith(
                op,
                (synth_lhs, &lhs_ty),
                (typed_value, &value_ty),
                op_span,
                span,
            )?;
            // Re-check assignability: catches literal-refined slots (e.g. `1|2|3`)
            // where arithmetic widens the result to `number`.
            let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
            let check_ty = compound_result_target(&lhs_ty, &target_ty);
            if !matches!(result_ty, Type::Error)
                && !matches!(check_ty, Type::Error)
                && !assignable(&result_ty, check_ty, self.resolver())
            {
                self.error_type_mismatch(value_span, check_ty, &result_ty, vec![]);
            }
            let synth_binary = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind,
                    span,
                    ty: result_ty.clone(),
                })
                .map_err(crate::typechecker::arena_failure)?;
            self.scopes.reset_parameter_read_type(&target.name);
            let narrowed_shadow_ty = self.renarrow_local_after_write(
                &target,
                entry.decl_scope,
                entry.write_type(),
                result_ty,
                None,
            )?;
            let target_ty = match entry.maybe_missing_storage() {
                Some(storage) => {
                    self.typed_ast.widened_bindings.insert(target.span);
                    storage
                }
                None => entry.storage_type().clone(),
            };
            return Ok(TypedStmtKind::AssignLocal {
                ident: target,
                target_ty,
                value: synth_binary,
                boxed: false,
                narrowed_shadow_ty,
            });
        }
        let visible = self.top_symbol_visible(&target.name, target.span)?;
        let global = self.top_symbols.get(&target.name).filter(|_| visible);
        Ok(if let Some(entry) = global {
            let kind_clone = entry.kind.clone();
            let prev_span = entry.declaration_span;
            let mangled = entry.mangled_name.clone();
            if self.imported_values.contains(&target.name) {
                return self.rejected_import_write(target, mangled, prev_span, value);
            }
            match kind_clone {
                ValueKind::Let { ty, .. } => {
                    self.compound_assign_global(target, mangled, ty, op, op_span, value, span)?
                }
                ValueKind::Const { ty, .. } => {
                    self.diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        span: target.span,
                        message: ts::cannot_assign_to_constant(&target.name),
                        help: vec![format!(
                            "declare with `let` if reassignment is required: `let {} = …;`",
                            target.name
                        )],
                        notes: vec![(prev_span, "declared as `const` here".to_string())],
                    });
                    let (typed_value, _) = self.infer_expr(value, Some(&ty))?;
                    TypedStmtKind::AssignGlobal {
                        ident: target,
                        mangled,
                        target_ty: ty,
                        value: typed_value,
                    }
                }
                ValueKind::Function { .. } => {
                    self.error_with_help(
                        target.span,
                        ts::cannot_assign_to_function(&target.name),
                        vec![
                            "top-level functions are immutable; declare a `let f = …` binding \
                             to reassign"
                                .to_string(),
                        ],
                    );
                    let (typed_value, _) = self.infer_expr(value, None)?;
                    TypedStmtKind::AssignGlobal {
                        ident: target,
                        mangled,
                        target_ty: Type::Error,
                        value: typed_value,
                    }
                }
            }
        } else {
            self.report_unresolved_target(&target.name, target.span);
            let (typed_value, _) = self.infer_expr(value, None)?;
            TypedStmtKind::AssignLocal {
                ident: target,
                target_ty: Type::Error,
                value: typed_value,
                boxed: false,
                narrowed_shadow_ty: None,
            }
        })
    }

    pub(super) fn infer_compound_assign_field(
        &mut self,
        receiver: ExprId,
        name: Ident,
        op: BinOp,
        op_span: Span,
        value: ExprId,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        let stmt_span = Span {
            file: recv_span.file,
            start: recv_span.start.min(value_span.start),
            end: recv_span.end.max(value_span.end),
        };
        match self.resolve_static_field_write(receiver, &name)? {
            StaticWrite::NotClassName => {}
            StaticWrite::Rejected { receiver } => {
                return self.poisoned_static_field_write(receiver, recv_span, &name, value);
            }
            StaticWrite::Resolved {
                class_mangled,
                mangled,
                ty,
            } => {
                let stmt = self.compound_assign_global(
                    name.clone(),
                    mangled,
                    ty,
                    op,
                    op_span,
                    value,
                    stmt_span,
                )?;
                self.invalidate_descendant_static_narrowings(&class_mangled, &name.name, name.span);
                return Ok(stmt);
            }
        }
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let rw_op = super::diagnostics::RwOp::Compound(op);
        let (typed_receiver, receiver_ty) = self.infer_expr(receiver, None)?;
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, recv_span)?;
        let invokes_accessor = self.property_access_may_run_code(&receiver_ty, &name.name);
        if invokes_accessor {
            self.invalidate_globals_after_call(name.span);
        }
        let target_path = self
            .expr_to_reference_path(
                self.typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?,
            )?
            .map(|mut p| {
                p.chain
                    .push(super::narrowing::PathElem::Field(name.name.clone()));
                p
            });
        let placeholder = |inferer: &mut Self| -> Result<_, CompilerFailure> {
            let (typed_value, _) = inferer.infer_expr(value, None)?;
            Ok(TypedStmtKind::AssignField {
                receiver: typed_receiver,
                name: name.clone(),
                value: typed_value,
                private_name: None,
            })
        };
        let result = if let Type::ClassRef { mangled, args, .. } = receiver_ty.peel() {
            let mangled = mangled.clone();
            let class_args = args.clone();
            match self.class_read_write_target(
                &mangled,
                &class_args,
                receiver,
                &receiver_ty,
                &name,
                rw_op,
            )? {
                Some(rw) => self.build_compound_assign_field(
                    typed_receiver,
                    name.clone(),
                    op,
                    op_span,
                    value,
                    &rw,
                    stmt_span,
                    None,
                )?,
                None => placeholder(self)?,
            }
        } else if crate::typechecker::rules::array_writes::rejects_named_write(
            &receiver_ty,
            &name.name,
        ) {
            // The shared typed-tree rule reports the restriction for both front ends.
            placeholder(self)?
        } else if self.try_report_method_assignment(name.span, &receiver_ty, &name.name) {
            placeholder(self)?
        } else if let Some((prop_sig, _, iface, _)) = self.find_property(&receiver_ty, &name.name) {
            if prop_sig.readonly {
                self.error_with_help(
                    name.span,
                    ts::read_only_property(&name.name),
                    vec![format!(
                        "cannot assign to readonly property `{}` on `{}`",
                        name.name, receiver_ty,
                    )],
                );
            }
            if self.try_report_nullable_rw_target(
                recv_span,
                &receiver_ty,
                &name,
                &prop_sig.ty,
                prop_sig.optional,
                rw_op,
            ) {
                placeholder(self)?
            } else {
                self.build_compound_assign_field(
                    typed_receiver,
                    name.clone(),
                    op,
                    op_span,
                    value,
                    &FieldRw::uniform(prop_sig.ty.clone()),
                    stmt_span,
                    Some(iface),
                )?
            }
        } else if matches!(receiver_ty, Type::Error) {
            placeholder(self)?
        } else if let Some(fields) = self.assignment_target_fields(&receiver_ty) {
            if let Some(field) = fields.get(&name.name).cloned().or_else(|| {
                self.resolver()
                    .index_for_name(&receiver_ty, &name.name)
                    .map(|index| crate::ObjectField {
                        ty: *index.value,
                        optional: false,
                        readonly: index.readonly,
                        method: false,
                    })
            }) {
                if field.readonly {
                    self.error_with_help(
                        name.span,
                        ts::read_only_property(&name.name),
                        vec![format!(
                            "cannot assign to readonly property `{}` on `{}`",
                            name.name, receiver_ty,
                        )],
                    );
                }
                if self.try_report_nullable_rw_target(
                    recv_span,
                    &receiver_ty,
                    &name,
                    &field.ty,
                    field.optional,
                    rw_op,
                ) {
                    placeholder(self)?
                } else {
                    let rw = FieldRw::uniform(field.ty.clone());
                    self.build_compound_assign_field(
                        typed_receiver,
                        name.clone(),
                        op,
                        op_span,
                        value,
                        &rw,
                        stmt_span,
                        None,
                    )?
                }
            } else {
                let help = self.definition_help(&receiver_ty);
                self.error_with_help(
                    name.span,
                    self.property_does_not_exist(&receiver_ty, &name.name),
                    help,
                );
                placeholder(self)?
            }
        } else {
            let recv_path = self.expr_to_reference_path(
                self.typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?,
            )?;
            self.report_unassignable_field_target(
                recv_span,
                &name,
                &receiver_ty,
                recv_path.as_ref(),
                Some(rw_op),
            );
            placeholder(self)?
        };
        if invokes_accessor {
            self.invalidate_globals_after_call(name.span);
        }
        if let Some(path) = target_path {
            self.invalidate_for_write(path, name.span);
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_compound_assign_field(
        &mut self,
        typed_receiver: ExprId,
        name: Ident,
        op: BinOp,
        op_span: Span,
        value: ExprId,
        rw: &FieldRw,
        stmt_span: Span,
        host_iface: Option<crate::MangledName>,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        let (typed_value, value_ty) =
            self.infer_expr(value, compound_value_hint(op, &rw.read).as_ref())?;
        // Built before the operator check so the check can name it as the
        // narrowing culprit.
        // A prelude interface property is read through its host getter, not a
        // struct field.
        let read_kind = match host_iface {
            Some(iface) => TypedExprKind::InterfacePropertyAccess {
                receiver: typed_receiver,
                iface,
                name: name.clone(),
            },
            None => TypedExprKind::FieldAccess {
                receiver: typed_receiver,
                name: name.clone(),
                private_name: None,
            },
        };
        let synth_lhs = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: read_kind,
                span: name.span,
                ty: rw.read.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let (result_ty, kind) = self.check_compound_arith(
            op,
            (synth_lhs, &rw.read),
            (typed_value, &value_ty),
            op_span,
            stmt_span,
        )?;
        // The setter's type decides, even beside a getter typed `never`.
        if !matches!(result_ty, Type::Error)
            && !matches!(rw.write, Type::Error)
            && !assignable(&result_ty, &rw.write, self.resolver())
        {
            self.error_type_mismatch(value_span, &rw.write, &result_ty, vec![]);
        }
        let synth_binary = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span: stmt_span,
                ty: result_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok(TypedStmtKind::AssignField {
            receiver: typed_receiver,
            name,
            value: synth_binary,
            private_name: None,
        })
    }

    pub(super) fn infer_compound_assign_index(
        &mut self,
        receiver: ExprId,
        index: ExprId,
        op: BinOp,
        op_span: Span,
        value: ExprId,
        _span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let value_span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        let stmt_span = Span {
            file: recv_span.file,
            start: recv_span.start.min(value_span.start),
            end: recv_span.end.max(value_span.end),
        };
        let (typed_receiver, receiver_ty) = self.infer_expr(receiver, None)?;
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, recv_span)?;
        let object = receiver_ty.is_structural_object()
            || matches!(receiver_ty.peel(), Type::ClassRef { .. });
        let (typed_index, key_ty) = if object {
            self.infer_object_key(index)?
        } else {
            self.infer_numeric_index(index)?
        };
        let elem_ty = if object {
            self.object_index_write_type(
                &receiver_ty,
                &key_ty,
                self.ast.try_expr(index).map_err(super::arena_failure)?.span,
            )
        } else {
            self.indexed_write_elem_ty(&receiver_ty, recv_span, recv_span)
        };
        let declared_read = if object {
            self.object_index_read_type(
                &receiver_ty,
                &key_ty,
                self.ast.try_expr(index).map_err(super::arena_failure)?.span,
            )
        } else {
            elem_ty.clone()
        };
        let read_ty = self.index_read_ty(typed_receiver, typed_index, &declared_read)?;
        if object {
            self.invalidate_globals_after_call(op_span);
        }
        let (typed_value, value_ty) =
            self.infer_expr(value, compound_value_hint(op, &elem_ty).as_ref())?;
        // Built before the operator check so the check can name it as the
        // narrowing culprit.
        let synth_lhs = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::IndexAccess {
                    receiver: typed_receiver,
                    index: typed_index,
                },
                span: recv_span,
                ty: read_ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let (result_ty, kind) = self.check_compound_arith(
            op,
            (synth_lhs, &read_ty),
            (typed_value, &value_ty),
            op_span,
            stmt_span,
        )?;
        let check_ty = compound_result_target(&read_ty, &elem_ty);
        if !matches!(result_ty, Type::Error)
            && !matches!(check_ty, Type::Error)
            && !assignable(&result_ty, check_ty, self.resolver())
        {
            self.error_type_mismatch(value_span, check_ty, &result_ty, vec![]);
        }
        let synth_binary = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span: stmt_span,
                ty: result_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        if object {
            self.invalidate_globals_after_call(op_span);
        }
        self.invalidate_index_write(
            typed_receiver,
            typed_index,
            self.ast.try_expr(index).map_err(super::arena_failure)?.span,
        )?;
        Ok(TypedStmtKind::AssignIndex {
            receiver: typed_receiver,
            index: typed_index,
            value: synth_binary,
            elem_ty,
        })
    }

    /// The result of `lhs op= rhs`, reported against `op_span` when the operator
    /// has no rule for the pair, and the operands to combine: `s += n` converts
    /// `n` as `s + n` does, at `span`, the assignment's. The operand expressions
    /// come along so a dead narrowing on either side can be named as the real
    /// cause — the guard is often written and correct, just not where the
    /// compound assignment sits.
    fn check_compound_arith(
        &mut self,
        op: BinOp,
        lhs: (ExprId, &Type),
        rhs: (ExprId, &Type),
        op_span: Span,
        span: Span,
    ) -> Result<(Type, TypedExprKind), crate::compiler_error::CompilerFailure> {
        let (lt, rt) = (lhs.1, rhs.1);
        if let Some(ty) = self.compound_accepts(op, lt, rt) {
            let kind = if op == BinOp::Add {
                self.addition_with_conversions(lhs, rhs, span)?
            } else {
                TypedExprKind::Binary {
                    op,
                    lhs: lhs.0,
                    rhs: rhs.0,
                }
            };
            return Ok((ty, kind));
        }
        let sym = binary_op_text(op);
        let culprit = self
            .nullable_binary_culprit(lhs, rhs, |l, r| self.compound_accepts(op, l, r).is_some());
        let help = if op == BinOp::Add {
            let span_of = |id: ExprId| {
                self.typed_ast
                    .try_expr(id)
                    .map(|expr| expr.span)
                    .map_err(crate::typechecker::arena_failure)
            };
            self.string_concat_fix(span_of(lhs.0)?, lt, span_of(rhs.0)?, rt)
                .map(|(_, help)| vec![help])
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let typed_span = |id: ExprId| {
            self.typed_ast
                .try_expr(id)
                .map(|expr| expr.span)
                .map_err(crate::typechecker::arena_failure)
        };
        let (message, help) = self.operator_error(
            op,
            &format!("{sym}="),
            (typed_span(lhs.0)?, lt),
            (typed_span(rhs.0)?, rt),
            help,
        );
        self.error_with_narrowing_hint(op_span, message, help, culprit)?;
        Ok((
            Type::Error,
            TypedExprKind::Binary {
                op,
                lhs: lhs.0,
                rhs: rhs.0,
            },
        ))
    }

    /// [`compound_arith_result`], with `+=` also concatenating a number or an
    /// `Error` onto a string, as `+` does.
    fn compound_accepts(&self, op: BinOp, lt: &Type, rt: &Type) -> Option<Type> {
        compound_arith_result(op, lt, rt).or_else(|| {
            if op == BinOp::Add {
                self.plus_accepts(lt, rt)
            } else {
                None
            }
        })
    }
}

/// The hint for a compound assignment's value: the target's widened read type,
/// except that a `never` target hints nothing, so the result's own type is
/// what gets reported against it, once. Nor does `+=`: its value need not
/// share the target's type (`s += n`, or `x += "a"` with `x` narrowed to a
/// number), and tsc gives `+`'s operands no contextual type either.
fn compound_value_hint(op: BinOp, read_ty: &Type) -> Option<Type> {
    if matches!(read_ty.peel(), Type::Never) || op == BinOp::Add {
        return None;
    }
    Some(read_ty.widen_literal())
}

/// The type a compound assignment's result must fit: the declared type, or
/// `never` when the target reads as `never` here, as tsc checks the result
/// against the narrowed read.
fn compound_result_target<'a>(read_ty: &'a Type, declared_ty: &'a Type) -> &'a Type {
    if matches!(read_ty.peel(), Type::Never) {
        return read_ty;
    }
    declared_ty
}

/// The arithmetic operator a compound assignment applies, as source text.
pub(super) fn binary_op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Pow => "**",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::UnsignedShr => ">>>",
        BinOp::Eq => "===",
        BinOp::NotEq => "!==",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::In => "in",
        BinOp::NullishCoalesce => "??",
    }
}

/// The operator's own accept rule, shared by the result computation, the
/// narrowing-culprit probe, and the nullable read-modify-write target check: each
/// must ask exactly what the failure asked, or it recommends a fix that doesn't
/// apply to the site.
pub(super) fn compound_arith_result(op: BinOp, lt: &Type, rt: &Type) -> Option<Type> {
    if matches!(lt.peel(), Type::Error) || matches!(rt.peel(), Type::Error) {
        return Some(Type::Error);
    }
    binary_arith_result(op, lt, rt)
}

/// The result of the arithmetic or bitwise binary operator `op` on `lt` and `rt`.
pub(super) fn binary_arith_result(op: BinOp, lt: &Type, rt: &Type) -> Option<Type> {
    if matches!(lt.peel(), Type::Error) || matches!(rt.peel(), Type::Error) {
        return Some(Type::Error);
    }
    match op {
        BinOp::Add => super::expr::plus_result(lt, rt),
        BinOp::UnsignedShr => {
            super::expr::arithmetic_result(lt, rt).filter(|ty| *ty == Type::Number)
        }
        BinOp::Sub
        | BinOp::Mul
        | BinOp::Div
        | BinOp::Rem
        | BinOp::Pow
        | BinOp::BitAnd
        | BinOp::BitOr
        | BinOp::BitXor
        | BinOp::Shl
        | BinOp::Shr => super::expr::arithmetic_result(lt, rt),
        _ => None,
    }
}

/// Views established by writes on a normal exit. Root views rebind to storage;
/// field views are rematerialized in the receiving scope.
fn assignment_narrowings(
    env: &narrowing::NarrowEnv,
    assigned: &std::collections::BTreeSet<narrowing::ReferencePath>,
) -> narrowing::NarrowEnv {
    env.iter()
        .filter(|(path, _)| assigned.contains(*path))
        .map(|(path, view)| (path.clone(), view.clone()))
        .collect()
}

struct ClauseOutcome {
    all_writes: narrowing::ClauseWrites,
    body: Option<StmtId>,
    exit: Option<narrowing::NarrowEnv>,
    assigned: std::collections::BTreeSet<narrowing::ReferencePath>,
}

fn apply_finally_to_exit(post: &mut Option<narrowing::NarrowEnv>, outcome: &ClauseOutcome) {
    match (&outcome.exit, post.as_mut()) {
        (Some(final_post), Some(post)) => {
            post.definitely_assigned
                .extend(final_post.definitely_assigned.iter().cloned());
            post.retain(|path, _| {
                !outcome
                    .all_writes
                    .paths
                    .iter()
                    .any(|p| p.is_prefix_of(path))
            });
            post.extend(assignment_narrowings(final_post, &outcome.assigned));
        }
        (None, _) => *post = None,
        _ => {}
    }
}

fn apply_finally_to_transfers(
    transfers: &mut Vec<(
        narrowing::NarrowEnv,
        std::collections::BTreeSet<narrowing::ReferencePath>,
    )>,
    range: std::ops::Range<usize>,
    outcome: &ClauseOutcome,
) -> Result<(), CompilerFailure> {
    if transfers.get(range.clone()).is_none() {
        return Err(super::inference_failure(
            "finally transfer snapshot range is invalid",
        ));
    }
    if outcome.exit.is_none() {
        transfers.drain(range);
        return Ok(());
    }
    for (env, assigned) in transfers
        .get_mut(range)
        .ok_or_else(|| super::inference_failure("finally transfer range changed"))?
    {
        let mut post = Some(std::mem::take(env));
        apply_finally_to_exit(&mut post, outcome);
        *env =
            post.ok_or_else(|| super::inference_failure("reachable finally lost its transfer"))?;
        assigned.extend(outcome.all_writes.paths.iter().cloned());
    }
    Ok(())
}

/// What runs on a loop's back edge, after the body and before its next pass: a
/// `for` update, then a `while`, `for`, or `do … while` condition.
#[derive(Clone, Copy, Default)]
pub(super) struct LoopTail {
    pub update: Option<StmtId>,
    pub condition: Option<ExprId>,
}

/// A body pass, and the states on its back edge.
pub(super) struct LoopBodyOutcome {
    pub body: StmtId,
    pub update: Option<StmtId>,
    pub assigned: std::collections::BTreeSet<narrowing::ReferencePath>,
    /// The state reaching the loop's condition: after the body and any update.
    pub head_edge: narrowing::NarrowEnv,
    /// The state entering the body's next pass: `head_edge` once the condition
    /// holds, or `head_edge` itself for a loop without one. None when the body
    /// cannot run again, because no pass reaches the back edge or the condition
    /// cannot hold there.
    pub next_pass: Option<narrowing::NarrowEnv>,
    pub reaches_back_edge: bool,
    /// Evolving paths whose in-progress type this pass observes before the body
    /// finishes growing them: read directly, or carried out of the loop by a
    /// `break`.
    pub observed_evolving: std::collections::BTreeSet<narrowing::ReferencePath>,
}

/// A `while` or `for` condition's check as it first runs.
struct FirstConditionCheck {
    condition: ExprId,
    true_env: narrowing::NarrowEnv,
    writes: std::collections::BTreeSet<narrowing::ReferencePath>,
    /// The diagnostics it reported, which the loop-head check replaces. They
    /// stay valid indices because the body is retyped, and its diagnostics
    /// truncated, only after them.
    diagnostic_range: std::ops::Range<usize>,
}

/// What a loop condition does on the back edge.
struct ConditionEffects {
    writes: std::collections::BTreeSet<narrowing::ReferencePath>,
    /// The whole state on its true branch, or none when it cannot hold there.
    after: Option<narrowing::NarrowEnv>,
}

/// The state a loop's update or condition runs in: `env`, over the enclosing
/// state with the narrowings under `dropped` removed.
struct LoopHead {
    env: narrowing::NarrowEnv,
    dropped: std::collections::BTreeSet<narrowing::ReferencePath>,
}

impl LoopHead {
    /// Before a `while` or `for` condition, which the state before the loop
    /// and every back edge reach. A path whose narrowing the join loses, or
    /// that the condition writes, has none there.
    fn before_every_pass(
        before_loop: narrowing::NarrowEnv,
        outcome: &LoopBodyOutcome,
        condition_writes: &std::collections::BTreeSet<narrowing::ReferencePath>,
    ) -> Self {
        let env = loop_head_env(&before_loop, outcome);
        let mut dropped = outcome.assigned.clone();
        dropped.extend(condition_writes.iter().cloned());
        dropped.extend(
            before_loop
                .keys()
                .chain(outcome.head_edge.keys())
                .filter(|path| !env.contains_key(*path))
                .cloned(),
        );
        LoopHead { env, dropped }
    }

    /// After a `do … while` body, which only the back edge reaches.
    fn after_every_pass(outcome: &LoopBodyOutcome) -> Self {
        LoopHead {
            env: outcome.head_edge.clone(),
            dropped: outcome.assigned.clone(),
        }
    }
}

/// Join complete snapshots from reachable paths. Their tombstones have already
/// removed invalidated views, so the union needs no additional write filtering.
fn join_reachable_envs(
    natural: Option<narrowing::NarrowEnv>,
    exits: Vec<narrowing::NarrowEnv>,
) -> Option<narrowing::NarrowEnv> {
    natural.into_iter().chain(exits).reduce(|a, b| {
        narrowing::union_envs(
            a,
            std::collections::BTreeSet::new(),
            b,
            std::collections::BTreeSet::new(),
        )
        .0
    })
}

/// The state before a loop joined with every back edge that reaches its head.
fn loop_head_env(
    before_loop: &narrowing::NarrowEnv,
    outcome: &LoopBodyOutcome,
) -> narrowing::NarrowEnv {
    if !outcome.reaches_back_edge {
        return before_loop.clone();
    }
    narrowing::union_envs(
        before_loop.clone(),
        Default::default(),
        outcome.head_edge.clone(),
        outcome.assigned.clone(),
    )
    .0
}

/// Widen each narrowing a body pass starts with that the next pass falsifies
/// to cover that pass too, or drop it when the next pass has none there or it
/// was already widened once. Returns whether any changed.
fn widen_entry_to_cover_next_pass(
    entry_env: &mut narrowing::NarrowEnv,
    outcome: &LoopBodyOutcome,
    widened: &mut std::collections::BTreeSet<narrowing::ReferencePath>,
) -> bool {
    let Some(next_pass) = &outcome.next_pass else {
        return false;
    };
    let falsified: Vec<_> = entry_env
        .iter()
        .filter(|(path, view)| {
            next_pass_falsifies(
                view,
                next_pass.get(*path),
                outcome.observed_evolving.contains(path),
            )
        })
        .map(|(path, view)| (path.clone(), view.clone()))
        .collect();
    for (path, view) in &falsified {
        entry_env.remove(path);
        let Some(post) = next_pass.get(path) else {
            continue;
        };
        if !widened.insert(path.clone()) {
            continue;
        }
        let single = |view: &narrowing::NarrowedView| {
            let mut env = narrowing::NarrowEnv::new();
            env.insert(path.clone(), view.clone());
            env
        };
        let joined = narrowing::union_envs(
            single(view),
            Default::default(),
            single(post),
            Default::default(),
        )
        .0;
        entry_env.extend_env(joined);
    }
    !falsified.is_empty()
}

/// Whether a narrowing `view` fails to cover the same path's `post` state on
/// the next pass, which has no narrowing there when `post` is `None`.
fn next_pass_falsifies(
    view: &narrowing::NarrowedView,
    post: Option<&narrowing::NarrowedView>,
    observed_in_pass: bool,
) -> bool {
    // A fresh empty array's element type is learned from growth in this pass.
    // If the body only grows it or reads its length, a second pass cannot
    // change a typed read. Other reads, and a `break` that leaves the loop
    // before the growth, may see prior iterations' elements.
    if !observed_in_pass
        && view.evolving == Some(narrowing::EvolvingType::Array)
        && super::evolving::array_element(&view.narrowed_ty) == Some(Type::Never)
        && post.is_some_and(|post| post.evolving == Some(narrowing::EvolvingType::Array))
    {
        return false;
    }
    // A literal the entry view rules out that the next pass doesn't rule
    // out disproves it too, though its type may hold the same members.
    post.is_none_or(|post| {
        narrowing::join_views(view, post).as_ref() != Some(&view.narrowed_ty)
            || !post.excluded_literals.is_superset(&view.excluded_literals)
    })
}

fn cond_is_static_true(
    _inferer: &Inferer<'_>,
    expr_id: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    Ok({
        matches!(
            _inferer
                .typed_ast
                .try_expr(expr_id)
                .map_err(crate::typechecker::arena_failure)?
                .kind,
            crate::TypedExprKind::Boolean(true)
        )
    })
}

/// A loop-entry view to drop or widen, keyed by its declaration rather than
/// the transient scope number assigned when an enclosing loop is retyped.
#[derive(Clone)]
pub(super) struct LoopEntryAdjustment {
    path: narrowing::ReferencePath,
    declaration: Option<Span>,
    narrowed_ty: Type,
    widened_ty: Option<Type>,
}

impl LoopEntryAdjustment {
    fn same_key(&self, other: &Self) -> bool {
        self.path == other.path
            && self.declaration == other.declaration
            && self.narrowed_ty == other.narrowed_ty
    }
}

impl Inferer<'_> {
    /// Retype while the next pass falsifies a narrowing the body starts with:
    /// an enclosing view, which is dropped, or one from the condition's true
    /// branch, which holds again on each pass but may narrow differently after
    /// what the body did, and is widened to cover it. Each retry drops a view
    /// or widens one for the only time, so retries terminate.
    pub(super) fn run_loop_body_with_fixed_point(
        &mut self,
        body: StmtId,
        mut entry_env: narrowing::NarrowEnv,
        body_span: Span,
        body_scope_floor: narrowing::ScopeId,
        tail: LoopTail,
    ) -> Result<LoopBodyOutcome, CompilerFailure> {
        self.apply_loop_entry_adjustments(body, body_span, &mut entry_env)?;
        let diag_len = self.diagnostics.len();
        let mats_len = self.pending_post_if_materializations.len();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        let (breaks_len, continues_len) = self
            .pending_joins
            .last()
            .map_or((0, 0), |f| (f.breaks.len(), f.continues.len()));
        let entry_reachable = self.reachable;
        let mut widened = std::collections::BTreeSet::new();
        let cached_len = self.loop_entry_adjustments.get(&body).map_or(0, Vec::len);

        loop {
            let outcome =
                self.run_body_pass(body, &entry_env, body_span, breaks_len, continues_len, tail)?;
            let outer_falsified = self.drop_narrowings_the_body_falsifies(
                body,
                &outcome,
                body_scope_floor,
                body_span,
            );
            let entry_falsified =
                widen_entry_to_cover_next_pass(&mut entry_env, &outcome, &mut widened);
            if outer_falsified.is_empty() && !entry_falsified {
                // An unresolved final diagnostic means this attempt cannot
                // justify reusing the speculative entry view on another pass.
                if self.diagnostics.len() != diag_len
                    && let Some(cached) = self.loop_entry_adjustments.get_mut(&body)
                {
                    cached.truncate(cached_len);
                }
                return Ok(outcome);
            }
            self.widen_outer_into_entry(&mut entry_env, outer_falsified, &outcome, &mut widened)?;
            // Discard speculative diagnostics and exits before retyping under
            // the widened state.
            self.diagnostics.truncate(diag_len);
            self.pending_post_if_materializations.truncate(mats_len);
            self.typed_ast.rest_packed_calls = rest_packed_before.clone();
            if let Some(frame) = self.pending_joins.last_mut() {
                frame.breaks.truncate(breaks_len);
                frame.continues.truncate(continues_len);
            }
            self.reachable = entry_reachable;
        }
    }

    /// Infer a clause from its possible entry state. An exception may occur
    /// before or after any write in an earlier clause, so those writes kill
    /// incoming guards; only normal completion contributes an exit.
    fn infer_isolated_clause(
        &mut self,
        clause: StmtId,
        entry_reachable: bool,
        uncertain_writes: &narrowing::ClauseWrites,
    ) -> Result<ClauseOutcome, CompilerFailure> {
        self.push_narrow_frame(narrowing::NarrowEnv::new());
        let span = self
            .ast
            .try_stmt(clause)
            .map_err(super::arena_failure)?
            .span;
        for path in &uncertain_writes.paths {
            self.drop_narrowings_under(path, narrowing::InvalidationReason::Write { span });
            if let Some(view) = uncertain_writes.evolving.get(path) {
                let mut possible = narrowing::NarrowEnv::new();
                possible.insert(path.clone(), view.clone());
                self.install_joined_narrowings(possible, span)?;
            }
        }
        self.reachable = entry_reachable;
        let evolving = self
            .snapshot_active_narrowings(0)
            .0
            .into_iter()
            .filter(|(_, view)| view.evolving.is_some())
            .collect();
        self.clause_write_scopes.push(narrowing::ClauseWrites {
            evolving,
            ..Default::default()
        });
        let body = self.infer_stmt(clause)?;
        let all_writes = self
            .clause_write_scopes
            .pop()
            .ok_or_else(|| super::inference_failure("clause write collector"))?;
        let exit = self.reachable.then(|| self.snapshot_active_narrowings(0).0);
        let (_, assigned) = self.pop_narrow_frame_capture()?;
        self.reachable = entry_reachable;
        Ok(ClauseOutcome {
            body,
            exit,
            assigned,
            all_writes,
        })
    }

    /// Give the body's next try each outer narrowing it falsified, widened to
    /// cover the next pass too, as `x: string` joined with `x: number` after
    /// `x = len(x)`. A path widened once already, or that the next pass does
    /// not narrow, stays dropped.
    fn widen_outer_into_entry(
        &mut self,
        entry_env: &mut narrowing::NarrowEnv,
        falsified: Vec<(narrowing::ReferencePath, narrowing::NarrowedView)>,
        outcome: &LoopBodyOutcome,
        widened: &mut std::collections::BTreeSet<narrowing::ReferencePath>,
    ) -> Result<(), CompilerFailure> {
        let Some(next_pass) = &outcome.next_pass else {
            return Ok(());
        };
        for (path, view) in falsified {
            let Some(post) = next_pass.get(&path) else {
                continue;
            };
            if entry_env.contains_key(&path) || !widened.insert(path.clone()) {
                continue;
            }
            let span = self
                .typed_ast
                .try_expr(view.source)
                .map_err(super::arena_failure)?
                .span;
            let Some(narrowed_ty) = narrowing::join_views(&view, post) else {
                continue;
            };
            entry_env.insert(
                path,
                narrowing::NarrowedView {
                    evolving: narrowing::join_view_inference(&view, post),
                    narrowed_ty,
                    facts: narrowing::TypeFacts::EMPTY,
                    excluded_literals: std::collections::BTreeSet::new(),
                    binding: self.mint_narrow_binding(span)?,
                    source: view.source,
                },
            );
        }
        Ok(())
    }

    /// Invalidate outer views that the next pass widens or kills, and give
    /// them back. Bindings declared within the body are recreated on each
    /// iteration.
    fn drop_narrowings_the_body_falsifies(
        &mut self,
        body: StmtId,
        outcome: &LoopBodyOutcome,
        body_scope_floor: narrowing::ScopeId,
        body_span: Span,
    ) -> Vec<(narrowing::ReferencePath, narrowing::NarrowedView)> {
        let Some(next_pass) = &outcome.next_pass else {
            return Vec::new();
        };
        let (active, _) = self.snapshot_active_narrowings(0);
        let falsified: Vec<_> = active
            .iter()
            .filter(|(path, view)| {
                let outlives_loop = match &path.root {
                    narrowing::BindingId::Local { decl_scope, .. } => {
                        *decl_scope < body_scope_floor
                    }
                    narrowing::BindingId::Global(_) | narrowing::BindingId::This => true,
                };
                outlives_loop
                    && outcome.assigned.iter().any(|p| p.is_prefix_of(path))
                    && next_pass_falsifies(
                        view,
                        next_pass.get(*path),
                        outcome.observed_evolving.contains(path),
                    )
            })
            .map(|(path, view)| (path.clone(), view.clone()))
            .collect();
        for (path, view) in &falsified {
            let mut adjustment = self.loop_entry_adjustment(path, &view.narrowed_ty);
            adjustment.widened_ty = next_pass.get(path).and_then(|post| {
                (view.evolving == Some(narrowing::EvolvingType::Array)
                    && post.evolving == Some(narrowing::EvolvingType::Array))
                .then(|| narrowing::join_views(view, post))
                .flatten()
            });
            if view.evolving.is_none() || adjustment.widened_ty.is_some() {
                let cached = self.loop_entry_adjustments.entry(body).or_default();
                if !cached.iter().any(|item| item.same_key(&adjustment)) {
                    cached.push(adjustment);
                }
            }
            self.drop_narrowings_under(
                path,
                narrowing::InvalidationReason::Write { span: body_span },
            );
        }
        falsified
    }

    /// Reuse widening discovered by an earlier pass through this syntax node.
    /// Inner loops therefore do not repeat their fixed point for every retry
    /// of every enclosing loop. Guards are still installed afresh by the body.
    fn apply_loop_entry_adjustments(
        &mut self,
        body: StmtId,
        span: Span,
        entry_env: &mut narrowing::NarrowEnv,
    ) -> Result<(), CompilerFailure> {
        let Some(cached) = self.loop_entry_adjustments.get(&body) else {
            return Ok(());
        };
        let (active, _) = self.snapshot_active_narrowings(0);
        let falsified: Vec<_> = active
            .iter()
            .filter_map(|(path, view)| {
                let key = self.loop_entry_adjustment(path, &view.narrowed_ty);
                cached
                    .iter()
                    .find(|item| item.same_key(&key))
                    .map(|item| (path.clone(), view.clone(), item.widened_ty.clone()))
            })
            .collect();
        for (path, view, widened_ty) in falsified {
            self.drop_narrowings_under(&path, narrowing::InvalidationReason::Write { span });
            if let Some(narrowed_ty) = widened_ty {
                entry_env.insert(
                    path,
                    narrowing::NarrowedView {
                        narrowed_ty,
                        evolving: Some(narrowing::EvolvingType::Array),
                        facts: narrowing::TypeFacts::EMPTY,
                        excluded_literals: Default::default(),
                        binding: self.mint_narrow_binding(span)?,
                        source: view.source,
                    },
                );
            }
        }
        Ok(())
    }

    fn loop_entry_adjustment(
        &self,
        path: &narrowing::ReferencePath,
        ty: &Type,
    ) -> LoopEntryAdjustment {
        let mut path = path.clone();
        let declaration = if let narrowing::BindingId::Local { name, decl_scope } = &mut path.root {
            let span = self
                .scopes
                .get_binding(name, *decl_scope)
                .map(|entry| entry.decl_span);
            *decl_scope = narrowing::ScopeId(0);
            span
        } else {
            None
        };
        LoopEntryAdjustment {
            path,
            declaration,
            narrowed_ty: ty.clone(),
            widened_ty: None,
        }
    }

    /// One walk of a loop body under `entry_env`: infer it, wrap the narrow
    /// regions the env calls for, and report what leaves on the back edge.
    fn run_body_pass(
        &mut self,
        body: StmtId,
        entry_env: &narrowing::NarrowEnv,
        body_span: Span,
        breaks_base: usize,
        continues_base: usize,
        tail: LoopTail,
    ) -> Result<LoopBodyOutcome, CompilerFailure> {
        self.push_narrow_frame(entry_env.clone());
        self.loop_direct_evolving_reads.push(Default::default());
        self.loop_depth += 1;
        let (typed_body, body_post) = self.infer_loop_body(body)?;
        self.loop_depth -= 1;
        let body_end_reachable = self.reachable;
        let (_, mut assigned) = self.pop_narrow_frame_capture()?;
        let evolving_break_paths = self.evolving_break_paths_since(breaks_base)?;
        let (continues, continued_assignments) = self.continue_exits_since(continues_base)?;
        assigned.extend(continued_assignments);
        let mut back_edge = join_reachable_envs(body_end_reachable.then_some(body_post), continues);
        let mut typed_update = None;
        // The update and the condition run on every back edge, `continue`s
        // included, whether or not the body falls off its end.
        self.reachable = back_edge.is_some();
        if let Some(update) = tail.update {
            let state = LoopHead {
                env: back_edge.clone().unwrap_or_default(),
                dropped: assigned.clone(),
            };
            let (typed, post, writes) = self.infer_loop_update(update, &state, body_span)?;
            typed_update = typed;
            back_edge = back_edge.map(|_| post);
            assigned.extend(writes);
        }
        let head_edge = back_edge.clone().unwrap_or_default();
        let reaches_back_edge = back_edge.is_some();
        let next_pass = match (tail.condition, back_edge) {
            (Some(condition), Some(edge)) => {
                let state = LoopHead {
                    env: edge,
                    dropped: assigned.clone(),
                };
                let effects = self.condition_effects(condition, &state, body_span)?;
                assigned.extend(effects.writes);
                effects.after
            }
            (_, edge) => edge,
        };
        let mut observed_evolving = self
            .loop_direct_evolving_reads
            .pop()
            .ok_or_else(|| super::inference_failure("loop read collector"))?;
        observed_evolving.extend(evolving_break_paths);
        Ok(LoopBodyOutcome {
            update: typed_update,
            head_edge,
            reaches_back_edge,
            body: self.wrap_narrow_regions(typed_body, entry_env, body_span)?,
            assigned,
            next_pass,
            observed_evolving,
        })
    }

    /// Infer a loop condition on the back edge, after the body's writes. Its
    /// diagnostics are dropped: the caller checks the condition once in a state
    /// that covers every pass.
    fn condition_effects(
        &mut self,
        condition: ExprId,
        state: &LoopHead,
        body_span: Span,
    ) -> Result<ConditionEffects, CompilerFailure> {
        let diag_len = self.diagnostics.len();
        let mats_len = self.pending_post_if_materializations.len();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        self.enter_loop_head(state, body_span)?;
        let (typed_condition, _) = self.infer_expr(condition, None)?;
        self.absorb_missing_in_test(typed_condition)?;
        let (true_env, _) = self.predicate_envs(typed_condition)?;
        let after = self.condition_can_hold(typed_condition)?.then(|| {
            let mut after = self.snapshot_active_narrowings(0).0;
            after.extend_env(true_env);
            after
        });
        let writes = self.leave_loop_head()?;
        self.diagnostics.truncate(diag_len);
        self.pending_post_if_materializations.truncate(mats_len);
        self.typed_ast.rest_packed_calls = rest_packed_before;
        Ok(ConditionEffects { writes, after })
    }

    /// Infer a `for` update in `state`, the back edge after the body's writes.
    /// Returns the typed update, the state after it, and the paths it writes.
    fn infer_loop_update(
        &mut self,
        update: StmtId,
        state: &LoopHead,
        body_span: Span,
    ) -> Result<
        (
            Option<StmtId>,
            narrowing::NarrowEnv,
            std::collections::BTreeSet<narrowing::ReferencePath>,
        ),
        CompilerFailure,
    > {
        let tail_env = self.enter_loop_head(state, body_span)?;
        let typed = self
            .infer_stmt(update)?
            .map(|body| {
                self.wrap_narrow_regions(
                    body,
                    &tail_env,
                    self.ast
                        .try_stmt(update)
                        .map_err(super::arena_failure)?
                        .span,
                )
            })
            .transpose()?;
        let post = self.snapshot_active_narrowings(0).0;
        let writes = self.leave_loop_head()?;
        Ok((typed, post, writes))
    }

    /// Enter `state`: the enclosing state without the narrowings under
    /// `state.dropped`, with `state.env` on top under fresh bindings. Returns
    /// that env, for wrapping what is inferred in it. Pair with
    /// `leave_loop_head`.
    fn enter_loop_head(
        &mut self,
        state: &LoopHead,
        span: Span,
    ) -> Result<narrowing::NarrowEnv, crate::compiler_error::CompilerFailure> {
        self.push_narrow_frame(narrowing::NarrowEnv::new());
        for path in &state.dropped {
            self.drop_narrowings_under(path, narrowing::InvalidationReason::Write { span });
        }
        let env = self.loop_tail_env(&state.env)?;
        self.push_narrow_frame(env.clone());
        Ok(env)
    }

    /// Leave the state `enter_loop_head` entered, and give the paths written
    /// in it.
    fn leave_loop_head(
        &mut self,
    ) -> Result<std::collections::BTreeSet<narrowing::ReferencePath>, CompilerFailure> {
        let (_, writes) = self.pop_narrow_frame_capture()?;
        self.pop_narrow_frame()?;
        Ok(writes)
    }

    /// Infer a `while` or `for` loop. Its condition runs before every pass, so
    /// each pass starts from the condition's true branch, and the condition is
    /// checked where the state before the loop meets every back edge. Returns
    /// the typed condition, update, and body.
    fn infer_condition_first_loop(
        &mut self,
        condition: Option<ExprId>,
        update: Option<StmtId>,
        body: StmtId,
        span: Span,
    ) -> Result<(Option<ExprId>, Option<StmtId>, StmtId), CompilerFailure> {
        let (before_loop, _) = self.snapshot_active_narrowings(0);
        let assignments_before: Vec<_> = self
            .narrow_scopes
            .iter()
            .map(|env| env.definitely_assigned.clone())
            .collect();
        let first_check = condition
            .map(|c| self.check_first_condition(c))
            .transpose()?;
        let true_env = first_check
            .as_ref()
            .map(|check| check.true_env.clone())
            .unwrap_or_default();
        let body_span = self.ast.try_stmt(body).map_err(super::arena_failure)?.span;
        let body_scope_floor = self.scopes.next_scope_id();
        let entry_reachable = self.reachable;
        self.push_pending_join_frame(narrowing::PendingJoinKind::Loop);
        let outcome = self.run_loop_body_with_fixed_point(
            body,
            true_env,
            body_span,
            body_scope_floor,
            LoopTail { update, condition },
        )?;
        let frame = self.pop_pending_join_frame()?;
        self.merge_assigned_into_outer(outcome.assigned.clone(), span);
        let (typed_cond, natural) = match first_check {
            Some(check) => {
                let head = LoopHead::before_every_pass(before_loop, &outcome, &check.writes);
                // The first check is speculative. Its later argument writes
                // cannot prove an earlier argument initialized on the recheck.
                // Body and loop-head inference balance their narrowing frames.
                for (env, assigned) in self.narrow_scopes.iter_mut().zip(assignments_before) {
                    env.definitely_assigned = assigned;
                }
                // The head covers the first run, so its check replaces that one.
                self.diagnostics.drain(check.diagnostic_range);
                // The head runs before every pass, whether or not the body
                // falls off its end.
                self.reachable = entry_reachable;
                let (typed, exit) =
                    self.check_condition_at_loop_head(check.condition, &head, body_span)?;
                (Some(typed), exit)
            }
            // `for (;;)` has no natural exit.
            None => (None, None),
        };
        let has_exit = self.fold_exits_into_outer(natural, frame.breaks, body_span)?;
        self.reachable = entry_reachable && has_exit;
        Ok((typed_cond, outcome.update, outcome.body))
    }

    /// Check a `while` or `for` condition as it first runs, for what its true
    /// branch gives the body's first pass.
    fn check_first_condition(
        &mut self,
        condition: ExprId,
    ) -> Result<FirstConditionCheck, CompilerFailure> {
        let diagnostics_from = self.diagnostics.len();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        self.clause_write_scopes.push(Default::default());
        let (typed, ty) = self.infer_expr(condition, None)?;
        self.absorb_missing_in_test(typed)?;
        let cond_span = self
            .ast
            .try_expr(condition)
            .map_err(super::arena_failure)?
            .span;
        self.check_condition_ty(&ty, cond_span);
        self.check_constant_truthiness(condition)?;
        let writes = self
            .clause_write_scopes
            .pop()
            .ok_or_else(|| super::inference_failure("condition write collector"))?;
        let (true_env, _) = self.predicate_envs(typed)?;
        // The loop-head recheck replaces this speculative check's typed tree.
        self.typed_ast.rest_packed_calls = rest_packed_before;
        Ok(FirstConditionCheck {
            condition,
            true_env,
            writes: writes.paths,
            diagnostic_range: diagnostics_from..self.diagnostics.len(),
        })
    }

    /// Check a loop condition in `head`, the state that reaches it on any pass,
    /// and give the state on its false exit, or none when it is literally `true`.
    fn check_condition_at_loop_head(
        &mut self,
        condition: ExprId,
        head: &LoopHead,
        body_span: Span,
    ) -> Result<(ExprId, Option<narrowing::NarrowEnv>), CompilerFailure> {
        let head_env = self.enter_loop_head(head, body_span)?;
        let cond_span = self
            .ast
            .try_expr(condition)
            .map_err(super::arena_failure)?
            .span;
        let (typed, ty) = self.infer_expr(condition, None)?;
        self.absorb_missing_in_test(typed)?;
        self.check_condition_ty(&ty, cond_span);
        self.check_constant_truthiness(condition)?;
        let (_, false_env) = self.predicate_envs(typed)?;
        let mut exit = self.snapshot_active_narrowings(0).0;
        exit.extend_env(false_env);
        let condition_assigned = self.leave_loop_head()?;
        self.merge_assigned_into_outer(condition_assigned, cond_span);
        let natural = (!cond_is_static_true(self, typed)?).then_some(exit);
        Ok((
            self.wrap_narrow_exprs(typed, &head_env, cond_span)?,
            natural,
        ))
    }

    /// Pattern lowering declares the `let` names of a destructuring `for`
    /// initializer before the loop, so every iteration shares them. Only a
    /// closure in the loop can tell them apart from the per-iteration copies
    /// JavaScript makes, so a closure that names one is rejected rather than
    /// miscompiled. Names are matched without regard to shadowing.
    fn check_for_pattern_init_captures(&mut self, loop_id: StmtId, loop_span: Span) {
        let Some(bindings) = self.ast.for_pattern_init_bindings.get(&loop_id) else {
            return;
        };
        let closures = self.closure_spans_within(loop_span);
        if closures.is_empty() {
            return;
        }
        let mut reported = std::collections::BTreeSet::new();
        let captures: Vec<(String, Span)> = self
            .binding_uses()
            .filter(|use_site| {
                closures
                    .iter()
                    .any(|closure| closure.encloses(use_site.span))
            })
            .filter(|use_site| bindings.iter().any(|binding| binding.name == use_site.name))
            .map(|use_site| (use_site.name.clone(), use_site.span))
            .filter(|(name, _)| reported.insert(name.clone()))
            .collect();
        for (name, span) in captures {
            self.error_with_help(
                span,
                format!(
                    "a closure captures `{name}`, which this `for` loop's destructuring \
                     initializer declares"
                ),
                vec![
                    "Submilli doesn't give destructured `for` bindings a fresh copy per \
                     iteration; destructure inside the loop body, or declare the bindings \
                     before the loop"
                        .to_string(),
                ],
            );
        }
    }

    /// The spans of the arrows, function expressions and nested function
    /// declarations inside `outer`.
    fn closure_spans_within(&self, outer: Span) -> Vec<Span> {
        let expressions = self
            .ast
            .source_expressions()
            .iter()
            .filter(|expr| {
                matches!(
                    expr.kind,
                    ExprKind::Arrow { .. } | ExprKind::FunctionExpression { .. }
                )
            })
            .map(|expr| expr.span);
        let declarations = self
            .ast
            .source_statements()
            .iter()
            .filter(|stmt| matches!(stmt.kind, StmtKind::Function { .. }))
            .map(|stmt| stmt.span);
        expressions
            .chain(declarations)
            .filter(|span| outer.encloses(*span))
            .collect()
    }

    /// Every identifier read and every assignment target in the source.
    fn binding_uses(&self) -> impl Iterator<Item = &crate::Ident> {
        let reads = self
            .ast
            .source_expressions()
            .iter()
            .filter_map(|expr| match &expr.kind {
                ExprKind::Identifier(name) => Some(name),
                _ => None,
            });
        let writes = self
            .ast
            .source_statements()
            .iter()
            .filter_map(|stmt| match &stmt.kind {
                StmtKind::Assign { target, .. } | StmtKind::CompoundAssign { target, .. } => {
                    Some(target)
                }
                _ => None,
            });
        reads.chain(writes)
    }

    /// Capture the normal exit before the body's lexical frame is removed.
    /// The loop tail needs guard facts as well as assignment facts; its own
    /// materialization filters out names declared inside this block.
    fn infer_loop_body(
        &mut self,
        body: StmtId,
    ) -> Result<(StmtId, narrowing::NarrowEnv), CompilerFailure> {
        let stmt = self
            .ast
            .try_stmt(body)
            .map_err(super::arena_failure)?
            .clone();
        let StmtKind::Block(stmts) = stmt.kind else {
            return Err(super::inference_failure("loop bodies are blocks"));
        };
        self.scopes.push();
        let mut typed_stmts = self.declare_nested_functions(body, &stmts)?;
        typed_stmts.extend(self.block_stmts_with_drain(&stmts, stmt.span)?);
        let post = self.snapshot_active_narrowings(0).0;
        self.scopes.pop();
        let typed = self
            .typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Block(typed_stmts),
                span: stmt.span,
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok((typed, post))
    }

    fn evolving_break_paths_since(
        &self,
        base_len: usize,
    ) -> Result<std::collections::BTreeSet<narrowing::ReferencePath>, CompilerFailure> {
        let frame = self
            .pending_joins
            .last()
            .ok_or_else(|| super::inference_failure("missing loop pending-join frame"))?;
        let exits = frame.breaks.get(base_len..).ok_or_else(|| {
            super::inference_failure("break snapshot offset exceeds pending transfers")
        })?;
        Ok(exits
            .iter()
            .flat_map(|(env, _)| env.iter())
            .filter(|(_, view)| view.evolving.is_some())
            .map(|(path, _)| path.clone())
            .collect())
    }

    fn continue_exits_since(
        &self,
        base_len: usize,
    ) -> Result<
        (
            Vec<narrowing::NarrowEnv>,
            std::collections::BTreeSet<narrowing::ReferencePath>,
        ),
        CompilerFailure,
    > {
        let frame = self
            .pending_joins
            .last()
            .ok_or_else(|| super::inference_failure("missing loop pending-join frame"))?;
        let exits = frame.continues.get(base_len..).ok_or_else(|| {
            super::inference_failure("continue snapshot offset exceeds pending transfers")
        })?;
        let envs = exits.iter().map(|(env, _)| env.clone()).collect();
        let assigned = exits
            .iter()
            .flat_map(|(_, assigned)| assigned.iter().cloned())
            .collect();
        Ok((envs, assigned))
    }

    /// Shared for-of source classification: what element type a `for-of` (or a
    /// synthesized iteration like `Array.from`) sees, and which desugar strategy
    /// applies. `None` means the type is not iterable.
    pub(super) fn classify_for_of_source(
        &mut self,
        iter_ty: &Type,
    ) -> Option<(Type, crate::ForOfKind)> {
        let mut seen_generics = std::collections::BTreeSet::new();
        self.classify_for_of_source_inner(iter_ty, &mut seen_generics)
    }

    fn classify_for_of_source_inner(
        &mut self,
        iter_ty: &Type,
        seen_generics: &mut std::collections::BTreeSet<u32>,
    ) -> Option<(Type, crate::ForOfKind)> {
        match iter_ty.peel() {
            ty if ty.is_regexp_match_array() => {
                Some((Type::regexp_element(), crate::ForOfKind::Array))
            }
            Type::Array(elem) => Some(((**elem).clone(), crate::ForOfKind::Array)),
            // Tuples are `$Array` at runtime, so the array desugar reads them
            // directly; the positions' union is what each element can be.
            Type::Tuple(elements) => Some((elements.element_union(), crate::ForOfKind::Array)),
            // Strings, literal ones included, iterate by code point through
            // `String#iterator`.
            ty if ty.is_string_shaped() => Some((Type::String, crate::ForOfKind::Iterable)),
            // Bytes iterate through `Uint8Array#iterator`.
            Type::Uint8Array => Some((Type::Number, crate::ForOfKind::Iterable)),
            // A union of arrays and tuples is one `$Array` at runtime too. It
            // follows the string arm, which takes unions of string literals.
            Type::Union(members) => {
                if let Some(element) = iter_ty.array_like_union_element() {
                    return Some((element, crate::ForOfKind::Array));
                }
                if members.is_empty() {
                    return None;
                }
                let mut elements = Vec::with_capacity(members.len());
                let mut all_iterators = true;
                let mut any_iterator = false;
                for member in members {
                    let (element, kind) =
                        self.classify_for_of_source_inner(member, seen_generics)?;
                    if kind == crate::ForOfKind::Iterator {
                        any_iterator = true;
                    } else {
                        all_iterators = false;
                    }
                    elements.push(element);
                }
                if all_iterators {
                    Some((Type::union(elements), crate::ForOfKind::Iterator))
                } else if !any_iterator {
                    Some((Type::union(elements), crate::ForOfKind::Iterable))
                } else {
                    None
                }
            }
            Type::Intersection(members) => {
                let mut iterator_element = None;
                for member in members {
                    match self.classify_for_of_source_inner(member, seen_generics) {
                        Some((element, crate::ForOfKind::Array | crate::ForOfKind::Iterable)) => {
                            return Some((element, crate::ForOfKind::Iterable));
                        }
                        Some((element, crate::ForOfKind::Iterator))
                            if iterator_element.is_none() =>
                        {
                            iterator_element = Some(element);
                        }
                        _ => {}
                    }
                }
                iterator_element.map(|element| (element, crate::ForOfKind::Iterator))
            }
            Type::GenericParam { id, .. } => {
                let id = *id;
                let bound = self.generic_constraints.get(&id).cloned()?;
                if !seen_generics.insert(id) {
                    return None;
                }
                let classified = self.classify_for_of_source_inner(&bound, seen_generics);
                seen_generics.remove(&id);
                match classified {
                    Some((element, crate::ForOfKind::Array | crate::ForOfKind::Iterable)) => {
                        Some((element, crate::ForOfKind::Iterable))
                    }
                    Some((element, crate::ForOfKind::Iterator)) => {
                        Some((element, crate::ForOfKind::Iterator))
                    }
                    _ => None,
                }
            }
            // Exact-name match keeps Iterator<U> on its own desugar path
            // (it declares `next()`, not `iterator()`, so it fails the structural check below).
            Type::InterfaceRef { name, args, .. } if name == "Iterator" && args.len() == 1 => {
                Some((args[0].clone(), crate::ForOfKind::Iterator))
            }
            Type::InterfaceRef {
                mangled,
                package: _,
                name,
                args,
            }
            | Type::ClassRef {
                mangled,
                package: _,
                name,
                args,
            } => self
                .structural_form(mangled, name, args)
                .and_then(|fields| fields.get("iterator").cloned())
                // A generic `iterator` would be called without type
                // arguments, so it doesn't make the value iterable.
                .and_then(|field| match field.ty {
                    Type::Function {
                        generics,
                        params,
                        ret,
                        ..
                    } if params.is_empty() && generics.is_empty() => match *ret {
                        Type::InterfaceRef {
                            name: rn, args: ra, ..
                        } if rn == "Iterator" && ra.len() == 1 => ra.into_iter().next(),
                        _ => None,
                    },
                    _ => None,
                })
                .map(|u| (u, crate::ForOfKind::Iterable)),
            _ => None,
        }
    }
}

/// Whether a binding declared `declared` starts narrowed to an initializer of
/// type `value`: only a union does (`boolean` as the `true | false` it is),
/// and only to a value that is neither rejected nor the declared type itself.
pub(super) fn initializer_may_narrow(declared: &Type, value: &Type) -> bool {
    matches!(declared.peel(), Type::Union(_) | Type::Boolean)
        && !matches!(value, Type::Error)
        && value != declared
}

#[cfg(test)]
mod tests {
    use super::super::test_support::run;

    #[test]
    fn nested_loop_retries_do_not_multiply() {
        // Sixteen nested loops recurse past the test harness's default stack;
        // compilation runs on the documented compiler stack.
        crate::compiler_thread::on_test_stack(|| {
            let shallow = nested_loop_expression_count(8);
            let deep = nested_loop_expression_count(16);
            assert!(
                deep < shallow * 12,
                "typed expression growth: {shallow} -> {deep}"
            );
            assert!(deep < 150_000, "excessive speculative expressions: {deep}");
        });
    }

    #[test]
    fn nested_evolving_loop_retries_do_not_multiply() {
        crate::compiler_thread::on_test_stack(|| {
            let shallow = nested_evolving_loop_expression_count(8, false);
            let deep = nested_evolving_loop_expression_count(16, false);
            assert!(
                deep < shallow * 4,
                "typed expression growth: {shallow} -> {deep}"
            );
        });
    }

    #[test]
    fn nested_evolving_reads_do_not_multiply_retries() {
        crate::compiler_thread::on_test_stack(|| {
            let shallow = nested_evolving_loop_expression_count(8, true);
            let deep = nested_evolving_loop_expression_count(16, true);
            assert!(
                deep < shallow * 4,
                "typed expression growth: {shallow} -> {deep}"
            );
        });
    }

    fn nested_evolving_loop_expression_count(depth: usize, read_previous: bool) -> usize {
        use std::fmt::Write;
        let mut source = String::from("function main(): number[] {\nconst a0 = [];\n");
        for i in 0..depth {
            writeln!(source, "for (const i{i} of [0]) {{").unwrap();
            if read_previous {
                writeln!(source, "const before{i} = a{i}.at(0) ?? 0;").unwrap();
            }
            writeln!(source, "const a{} = [];", i + 1).unwrap();
        }
        writeln!(source, "a{depth}.push(1);").unwrap();
        for i in (0..depth).rev() {
            if read_previous {
                writeln!(source, "a{i}.push(a{}.length + before{i});", i + 1).unwrap();
            } else {
                writeln!(source, "a{i}.push(a{}.length);", i + 1).unwrap();
            }
            source.push_str("}\n");
        }
        source.push_str("return a0;\n}");
        let (ast, diagnostics) = run(&source);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics: {diagnostics:?}"
        );
        ast.exprs_len()
    }

    fn nested_loop_expression_count(depth: usize) -> usize {
        use std::fmt::Write;
        let mut source = String::from("function main(): void {\n");
        for i in 0..depth {
            writeln!(
                source,
                "let x{i}: string | number | boolean | null = null; x{i} = 'a';"
            )
            .unwrap();
            writeln!(
                source,
                "let y{i}: string | number | boolean | null = null; y{i} = 'a';"
            )
            .unwrap();
            writeln!(source, "let i{i} = 0;").unwrap();
        }
        for i in 0..depth {
            writeln!(source, "while (x{i} !== null && y{i} !== null && typeof x{i} !== 'boolean' && i{i} < 2) {{ i{i}++;").unwrap();
        }
        for i in (0..depth).rev() {
            for j in 0..=i {
                writeln!(
                    source,
                    "if (i{j} > 7) {{ x{j} = {j}; }} else if (i{j} > 9) {{ y{j} = true; }}"
                )
                .unwrap();
            }
            source.push_str("}\n");
        }
        source.push('}');
        let (ast, diagnostics) = run(&source);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics: {diagnostics:?}"
        );
        ast.exprs_len()
    }

    /// A rejected write checks its value against the field's *write* type, so an
    /// accessor pair that takes wider than it returns does not earn a second
    /// error. The count is the property — one rejection, not a rejection plus a
    /// mismatch the program has not committed — and no fixture directive can
    /// express a count.
    #[test]
    fn a_rejected_write_does_not_blame_a_value_its_setter_accepts() {
        for source in [
            // Nullable receiver: the hint comes from the null-stripped type.
            "class C { private n: number = 0; get v(): number { return this.n; } \
             set v(s: number | null) { this.n = 1; } }\n\
             function main(): string { let c: C | null = new C() as C | null; c.v = null; return \"x\"; }",
            // Union receiver: the hint comes from the members' agreed write type.
            "class A { private n: number = 0; get v(): number { return this.n; } \
             set v(s: number | null) { this.n = 1; } }\n\
             class B { private n: number = 0; get v(): number { return this.n; } \
             set v(s: number | null) { this.n = 2; } }\n\
             function main(): string { let u: A | B = new A() as A | B; u.v = null; return \"x\"; }",
        ] {
            let (_, diags) = run(source);
            let errors: Vec<&crate::Diagnostic> = diags
                .iter()
                .filter(|d| d.severity == crate::Severity::Error)
                .collect();
            assert_eq!(
                errors.len(),
                1,
                "expected one error for:\n{source}\ngot {errors:?}"
            );
        }
    }

    /// The other half of that contract: a value the setter really does reject is
    /// still reported, so the hint narrows the blame rather than removing it.
    #[test]
    fn a_rejected_write_still_reports_a_value_its_setter_rejects() {
        let (_, diags) = run(
            "class C { private n: number = 0; get v(): number { return this.n; } \
             set v(s: number | null) { this.n = 1; } }\n\
             function main(): string { let c: C | null = new C(); c.v = \"s\"; return \"x\"; }",
        );
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Type 'string' is not assignable to type 'number | null'.")),
            "value error lost: {diags:?}"
        );
    }

    #[test]
    fn if_with_boolean_condition() {
        let (_, diags) = run("function f(): void { if (true) { } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn if_with_truthiness_condition() {
        let (_, diags) = run("function f(): void { if (1) { } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn if_with_void_condition_diagnoses() {
        let (_, d) = run("function g(): void { } function f(): void { if (g()) { } }");
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].message,
            "An expression of type 'void' cannot be tested for truthiness."
        );
    }

    #[test]
    fn while_with_boolean_condition() {
        let (_, diags) = run("function f(): void { while (true) { } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn while_with_truthiness_condition() {
        let (_, diags) = run("function f(): void { let n: number = 0; while (n) { } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn throw_error_value_ok() {
        let (_, diags) = run(r#"function f(): void { throw new Error("boom"); }"#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn throw_non_error_diagnoses() {
        let (_, d) = run(r#"function f(): void { throw "oops"; }"#);
        assert!(
            d.iter()
                .any(|x| x.message == "expected `Error`, got `string`"),
            "expected throw-type diagnostic, got: {d:?}",
        );
    }

    #[test]
    fn try_catch_finally_ok() {
        let (_, diags) = run(r#"function f(): void { try { } catch (e: Error) { } finally { } }"#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn try_catch_binding_reads_as_error() {
        let (_, diags) =
            run(r#"function f(): void { try { } catch (e: Error) { console.log(e.message); } }"#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn untyped_catch_binding_reads_as_error() {
        let (_, diags) =
            run(r#"function f(): void { try { } catch (e) { console.log(e.message); } }"#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn catch_non_error_type_diagnoses() {
        let (_, d) = run(r#"function f(): void { try { } catch (e: string) { } }"#);
        assert!(
            d.iter().any(|x| x.message
                == "Catch clause variable type annotation must be 'any' or 'unknown' if specified."),
            "expected catch-type diagnostic, got: {d:?}",
        );
    }
}

#[cfg(test)]
mod invariant_tests {
    use super::super::test_support::with_inferer;
    use super::*;

    #[test]
    fn invalid_transfer_snapshots_return_internal_errors() {
        with_inferer(|tc| {
            assert!(matches!(
                tc.continue_exits_since(0),
                Err(CompilerFailure::Internal { .. })
            ));
            tc.push_pending_join_frame(narrowing::PendingJoinKind::Loop);
            assert!(matches!(
                tc.continue_exits_since(1),
                Err(CompilerFailure::Internal { .. })
            ));
            let outcome = ClauseOutcome {
                all_writes: Default::default(),
                body: None,
                exit: Some(Default::default()),
                assigned: Default::default(),
            };
            assert!(matches!(
                tc.apply_finally_to_pending(&[], &[], &outcome),
                Err(CompilerFailure::Internal { .. })
            ));
            for exit in [None, Some(narrowing::NarrowEnv::new())] {
                let outcome = ClauseOutcome {
                    exit,
                    all_writes: Default::default(),
                    body: None,
                    assigned: Default::default(),
                };
                let mut transfers = Vec::new();
                assert!(matches!(
                    apply_finally_to_transfers(&mut transfers, 0..1, &outcome),
                    Err(CompilerFailure::Internal { .. })
                ));
            }
        });
    }
}
