//! An assignment used as a value: `b = (a = 3)`, `while ((m = next()) !== null)`.

use crate::compiler_error::CompilerFailure;

use crate::{
    BinOp, ExprId, ExprKind, Ident, Span, StmtId, Type, TypedExpr, TypedExprKind, TypedStmt,
    TypedStmtKind,
};

use super::{Inferer, narrowing};

impl Inferer<'_> {
    /// Infers the assignment exactly as its statement form, so it gets every
    /// check and narrowing that statement gets, then yields the assigned value
    /// at the value's own type, as TypeScript types `x = v` by `v`.
    ///
    /// The value is held in a temporary and yielded from there. Reading the
    /// target back would evaluate a field or index receiver twice, and a
    /// setter's getter or a `Uint8Array` store need not return what was set.
    /// A field or index target's receiver and index are held too, so each is
    /// evaluated once, before the value, as in JavaScript.
    pub(super) fn infer_assign_expr(
        &mut self,
        target: ExprId,
        op: Option<(BinOp, Span)>,
        value: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mut assignment = self.infer_assignment(target, op, value, span)?;
        if let TypedStmtKind::AssignLocal {
            target_ty: Type::Error,
            ..
        } = assignment
        {
            // An unresolved target, already reported.
            let stmts = vec![self.push_typed_stmt(assignment, span)?];
            let result = self.error_placeholder_expr(span)?;
            return Ok((TypedExprKind::Sequence { stmts, result }, Type::Error));
        }
        let mut stmts = Vec::new();
        let held_value = if let TypedStmtKind::AssignLocal { value, .. }
        | TypedStmtKind::AssignGlobal { value, .. } = &mut assignment
        {
            let held_value = self.hold_in_temp(*value, "value", &mut stmts)?;
            *value = held_value;
            stmts.push(self.push_typed_stmt(assignment, span)?);
            held_value
        } else {
            self.sequence_member_assignment(assignment, span, &mut stmts)?
        };
        let result = self.reread_temp(held_value)?;
        let ty = self
            .typed_ast
            .try_expr(result)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        Ok((TypedExprKind::Sequence { stmts, result }, ty))
    }

    /// [`Self::narrowing_source_ty`] of the expression `id`, `expr`. A read
    /// widened with `undefined` where it may find no value narrows from its
    /// written type, as in tsc: the check that widened it already handles a
    /// missing value, so `undefined` doesn't reach the narrowed branches.
    pub(super) fn narrowing_source_ty_at(
        &self,
        id: crate::ExprId,
        expr: &TypedExpr,
    ) -> Result<Type, crate::compiler_error::CompilerFailure> {
        match self.typed_ast.widened_missing_reads.get(&id) {
            Some(written) => Ok(written.clone()),
            None => self.narrowing_source_ty(expr),
        }
    }

    /// The type a condition narrows from when it tests `expr`. An assignment
    /// used as a value has the value's type, as TypeScript gives it, but the
    /// narrowing lands on the binding, which a `readonly` declaration keeps
    /// readonly: `(a = [0]) !== null` must not hand `a` a mutable array.
    pub(super) fn narrowing_source_ty(
        &self,
        expr: &TypedExpr,
    ) -> Result<Type, crate::compiler_error::CompilerFailure> {
        let TypedExprKind::Sequence { stmts, .. } = &expr.kind else {
            return Ok(expr.ty.clone());
        };
        let value_ty = expr.ty.clone();
        let Some(&last) = stmts.last() else {
            return Ok(value_ty);
        };
        let statement = &self
            .typed_ast
            .try_stmt(last)
            .map_err(crate::typechecker::arena_failure)?
            .kind;
        let (declared, value, annotated, evolving) = match statement {
            TypedStmtKind::AssignLocal {
                ident,
                target_ty,
                value,
                ..
            } => (
                self.scopes
                    .get(&ident.name)
                    .map_or(target_ty, |entry| &entry.ty),
                value,
                self.is_local_annotated(&ident.name),
                self.evolving_binding_path(ident).is_some(),
            ),
            TypedStmtKind::AssignGlobal {
                mangled,
                target_ty,
                value,
                ..
            } => (
                target_ty,
                value,
                self.is_global_annotated(mangled),
                self.is_evolving_path(&narrowing::ReferencePath::root(
                    narrowing::BindingId::Global(mangled.clone()),
                )),
            ),
            _ => return Ok(value_ty),
        };
        let flow_ty = self.assigned_flow_type(declared, annotated, *value, value_ty)?;
        if evolving {
            return Ok(flow_ty);
        }
        Ok(self.assignment_narrowed_ty(declared, flow_ty))
    }

    /// A field or index assignment, with its receiver, index, and value held.
    /// Returns the temporary holding the value.
    fn sequence_member_assignment(
        &mut self,
        assignment: TypedStmtKind,
        span: Span,
        stmts: &mut Vec<StmtId>,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        Ok(match assignment {
            TypedStmtKind::AssignField {
                receiver,
                name,
                value,
                private_name: _,
            } => self.sequence_field_assignment(receiver, name, value, span, stmts)?,
            TypedStmtKind::AssignIndex {
                receiver,
                index,
                value,
                elem_ty,
            } => self.sequence_index_assignment(receiver, index, value, elem_ty, span, stmts)?,
            other => {
                return Err(super::inference_failure(&format!(
                    "assignment inferred an unexpected statement: {other:?}"
                )));
            }
        })
    }

    fn infer_assignment(
        &mut self,
        target: ExprId,
        op: Option<(BinOp, Span)>,
        value: ExprId,
        span: Span,
    ) -> Result<TypedStmtKind, CompilerFailure> {
        Ok(
            match (
                self.ast
                    .try_expr(target)
                    .map_err(super::arena_failure)?
                    .kind
                    .clone(),
                op,
            ) {
                (ExprKind::Identifier(ident), None) => self.infer_assign(ident, value)?,
                (ExprKind::Identifier(ident), Some((op, op_span))) => {
                    self.infer_compound_assign(ident, op, op_span, value, span)?
                }
                (ExprKind::FieldAccess { receiver, name }, None) => {
                    self.infer_assign_field(receiver, name, value)?
                }
                (ExprKind::FieldAccess { receiver, name }, Some((op, op_span))) => {
                    self.infer_compound_assign_field(receiver, name, op, op_span, value)?
                }
                (ExprKind::IndexAccess { receiver, index }, None) => {
                    self.infer_assign_index(receiver, index, value, span)?
                }
                (ExprKind::IndexAccess { receiver, index }, Some((op, op_span))) => {
                    self.infer_compound_assign_index(receiver, index, op, op_span, value, span)?
                }
                _ => {
                    return Err(super::inference_failure(
                        "the parser only builds assignments to valid targets",
                    ));
                }
            },
        )
    }

    /// Returns the temporary holding the assigned value.
    fn sequence_field_assignment(
        &mut self,
        receiver: ExprId,
        name: Ident,
        value: ExprId,
        span: Span,
        stmts: &mut Vec<StmtId>,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let held_receiver = self.hold_in_temp(receiver, "receiver", stmts)?;
        self.redirect_compound_read(value, receiver, held_receiver, None)?;
        let held_value = self.hold_in_temp(value, "value", stmts)?;
        let assignment = TypedStmtKind::AssignField {
            receiver: held_receiver,
            name,
            value: held_value,
            private_name: None,
        };
        stmts.push(self.push_typed_stmt(assignment, span)?);
        Ok(held_value)
    }

    /// Returns the temporary holding the assigned value.
    fn sequence_index_assignment(
        &mut self,
        receiver: ExprId,
        index: ExprId,
        value: ExprId,
        elem_ty: Type,
        span: Span,
        stmts: &mut Vec<StmtId>,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let held_receiver = self.hold_in_temp(receiver, "receiver", stmts)?;
        let held_index = self.hold_in_temp(index, "index", stmts)?;
        let held = HeldIndex {
            original: index,
            held: held_index,
        };
        self.redirect_compound_read(value, receiver, held_receiver, Some(held))?;
        let held_value = self.hold_in_temp(value, "value", stmts)?;
        let assignment = TypedStmtKind::AssignIndex {
            receiver: held_receiver,
            index: held_index,
            value: held_value,
            elem_ty,
        };
        stmts.push(self.push_typed_stmt(assignment, span)?);
        Ok(held_value)
    }

    pub(super) fn push_typed_stmt(
        &mut self,
        kind: TypedStmtKind,
        span: Span,
    ) -> Result<StmtId, crate::compiler_error::CompilerFailure> {
        self.typed_ast
            .try_push_stmt(TypedStmt { kind, span })
            .map_err(crate::typechecker::arena_failure)
    }

    fn error_placeholder_expr(
        &mut self,
        span: Span,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        self.typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Null,
                span,
                ty: Type::Error,
            })
            .map_err(crate::typechecker::arena_failure)
    }

    /// Declares a `const` temporary holding `expr`, and returns a read of it.
    pub(super) fn hold_in_temp(
        &mut self,
        expr: ExprId,
        role: &str,
        stmts: &mut Vec<StmtId>,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let TypedExpr { span, ty, .. } = self
            .typed_ast
            .try_expr(expr)
            .map_err(crate::typechecker::arena_failure)?
            .clone();
        // `#` cannot occur in a source identifier, and the expression id is
        // unique, so the name cannot collide.
        let name = Ident {
            name: format!("#assign_{role}_{}", expr.0),
            span,
        };
        self.record_held_value(name.name.clone(), expr);
        // A missing read the assignment took passes through as it is: the
        // temporary's reads are checks, and one typed with a type parameter
        // keeps a present flag for the target to copy.
        let widened = self.typed_ast.widened_missing_reads.get(&expr).cloned();
        if widened.is_some() && ty.has_type_parameter_member() {
            // No read of the temporary throws, so it needs no message.
            self.typed_ast
                .maybe_missing_locals
                .entry(name.span)
                .or_insert(crate::MaybeMissingLocal {
                    message: String::new(),
                    has_present_flag: true,
                });
        }
        stmts.push(self.push_typed_stmt(
            TypedStmtKind::Const {
                name: name.clone(),
                ty: ty.clone(),
                value: expr,
                doc: None,
            },
            span,
        )?);
        let read = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::LocalRef {
                    ident: name,
                    boxed: false,
                },
                span,
                ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        if let Some(written) = widened {
            self.typed_ast.widened_missing_reads.insert(read, written);
        }
        Ok(read)
    }

    pub(super) fn reread_temp(
        &mut self,
        held: ExprId,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let read = self
            .typed_ast
            .try_expr(held)
            .map_err(crate::typechecker::arena_failure)?
            .clone();
        let reread = self
            .typed_ast
            .try_push_expr(read)
            .map_err(crate::typechecker::arena_failure)?;
        if let Some(written) = self.typed_ast.widened_missing_reads.get(&held).cloned() {
            self.typed_ast.widened_missing_reads.insert(reread, written);
        }
        Ok(reread)
    }

    /// A compound assignment's value reads the target through the same
    /// receiver (and index) expression it writes. Point that read at the held
    /// temporaries, so the receiver is evaluated once.
    fn redirect_compound_read(
        &mut self,
        value: ExprId,
        receiver: ExprId,
        held_receiver: ExprId,
        index: Option<HeldIndex>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let TypedExprKind::Binary { lhs, .. } = self
            .typed_ast
            .try_expr(value)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            return Ok(());
        };
        let _: () = match &mut self
            .typed_ast
            .try_expr_mut(lhs)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        {
            TypedExprKind::FieldAccess { receiver: read, .. } if *read == receiver => {
                *read = held_receiver;
            }
            TypedExprKind::IndexAccess {
                receiver: read,
                index: read_index,
            } if *read == receiver => {
                *read = held_receiver;
                if let Some(index) = index
                    && *read_index == index.original
                {
                    *read_index = index.held;
                }
            }
            _ => {}
        };
        Ok(())
    }

    /// The binding an assignment used as a value writes, when it is a local or
    /// global. `(m = next()) !== null` tests the value just written to `m`, so
    /// it narrows `m`.
    pub(super) fn sequence_binding_path(
        &self,
        stmts: &[StmtId],
    ) -> Result<Option<narrowing::ReferencePath>, crate::compiler_error::CompilerFailure> {
        Ok(
            match &self
                .typed_ast
                .try_stmt(*match stmts.last() {
                    Some(value) => value,
                    None => return Ok(None),
                })
                .map_err(crate::typechecker::arena_failure)?
                .kind
            {
                TypedStmtKind::AssignLocal { ident, .. } => {
                    let Some(entry) = self.scopes.get(&ident.name) else {
                        return Ok(None);
                    };
                    Some(narrowing::ReferencePath::root(
                        narrowing::BindingId::Local {
                            name: ident.name.clone(),
                            decl_scope: entry.decl_scope,
                        },
                    ))
                }
                TypedStmtKind::AssignGlobal { mangled, .. } => Some(
                    narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled.clone())),
                ),
                _ => None,
            },
        )
    }

    /// Removes from `env` what the assignments among the typed expressions
    /// after `read` and up to `end` invalidate. A narrowing is a fact about a
    /// value read at `read`; a write evaluated after it in the same condition
    /// (`x !== null && f(x = null)`) replaces that value before the branch runs.
    /// Expressions are allocated after their operands, so the ids in
    /// `read + 1 ..= end` are the ones inferred after `read` finished.
    pub(super) fn forget_later_writes(
        &self,
        env: &mut narrowing::NarrowEnv,
        read: ExprId,
        end: ExprId,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if env.is_empty() {
            return Ok(());
        }
        forget_writes(env, &self.writes_between(read, end)?);
        Ok(())
    }

    /// Writes evaluated after `read` on the way to `end`. Deferred function
    /// bodies are opaque; a directly invoked closure contributes its body's effects.
    pub(super) fn writes_between(
        &self,
        read: ExprId,
        end: ExprId,
    ) -> Result<Vec<narrowing::ReferencePath>, crate::compiler_error::CompilerFailure> {
        use crate::tree_height::{Node, typed_children};
        let mut written = Vec::new();
        let mut pending = vec![(Node::Expr(end), false)];
        let mut seen = std::collections::HashSet::new();
        let mut may_write_globals = false;
        while let Some((node, invoked_body)) = pending.pop() {
            if seen.contains(&(node, invoked_body)) {
                continue;
            }
            seen.try_reserve(1)
                .map_err(|_| super::inference_failure("cannot allocate effect traversal"))?;
            seen.insert((node, invoked_body));
            match node {
                Node::Expr(id) => {
                    if !invoked_body && id.0 <= read.0 {
                        continue;
                    }
                    let kind = &self
                        .typed_ast
                        .try_expr(id)
                        .map_err(super::arena_failure)?
                        .kind;
                    // Defining a function does not run it. A direct invocation
                    // adds its body explicitly below, retaining precise IIFE effects.
                    if matches!(kind, TypedExprKind::Closure { .. }) {
                        continue;
                    }
                    if let TypedExprKind::CallClosure { callee, .. } = kind
                        && let Some(body) = self.directly_invoked_body(*callee)?
                    {
                        pending.try_reserve(1).map_err(|_| {
                            super::inference_failure("cannot allocate effect traversal")
                        })?;
                        // The body is allocated before the arguments, but runs
                        // after them. Its IDs cannot define the read boundary.
                        pending.push((
                            match body {
                                crate::ClosureBody::Expr(id) => Node::Expr(id),
                                crate::ClosureBody::Block(id) => Node::Stmt(id),
                            },
                            true,
                        ));
                    }
                    may_write_globals |= self.expression_may_write_globals(kind)?;
                    if let TypedExprKind::Sequence { stmts, .. } = kind
                        && let Some(path) = self.sequence_written_path(stmts)?
                    {
                        self.push_written_path(&mut written, path)?;
                    }
                    if let TypedExprKind::PostfixUnary {
                        target: crate::PostfixTarget::Global { mangled, .. },
                        ..
                    } = kind
                    {
                        self.push_written_path(
                            &mut written,
                            narrowing::ReferencePath::root(narrowing::BindingId::Global(
                                mangled.clone(),
                            )),
                        )?;
                    }
                }
                Node::Stmt(id) => {
                    let kind = &self
                        .typed_ast
                        .try_stmt(id)
                        .map_err(super::arena_failure)?
                        .kind;
                    may_write_globals |= self.statement_may_write_globals(kind)?;
                    if let TypedStmtKind::AssignGlobal { mangled, .. } = kind {
                        self.push_written_path(
                            &mut written,
                            narrowing::ReferencePath::root(narrowing::BindingId::Global(
                                mangled.clone(),
                            )),
                        )?;
                    }
                }
            }
            for child in typed_children(&self.typed_ast, node)? {
                pending
                    .try_reserve(1)
                    .map_err(|_| super::inference_failure("cannot allocate effect traversal"))?;
                pending.push((child, invoked_body));
            }
        }
        if may_write_globals {
            written.extend(self.function_written_global_paths());
        }
        Ok(written)
    }

    fn push_written_path(
        &self,
        written: &mut Vec<narrowing::ReferencePath>,
        path: narrowing::ReferencePath,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let descendants = if let narrowing::BindingId::Global(mangled) = &path.root {
            self.descendant_static_globals_for_global(mangled)
        } else {
            Vec::new()
        };
        let count = 1usize
            .checked_add(descendants.len())
            .ok_or_else(|| super::inference_failure("cannot allocate effect paths"))?;
        written
            .try_reserve(count)
            .map_err(|_| super::inference_failure("cannot allocate effect paths"))?;
        written.push(path);
        for desc in descendants {
            written.push(narrowing::ReferencePath::root(
                narrowing::BindingId::Global(desc),
            ));
        }
        Ok(())
    }

    pub(super) fn directly_invoked_body(
        &self,
        callee: ExprId,
    ) -> Result<Option<crate::ClosureBody>, CompilerFailure> {
        let kind = &self
            .typed_ast
            .try_expr(callee)
            .map_err(super::arena_failure)?
            .kind;
        Ok(match kind {
            TypedExprKind::Closure { body, .. } => Some(body.clone()),
            _ => None,
        })
    }

    /// The path an assignment sequence writes, or the root it writes under
    /// when the exact path has no reference form (a computed index).
    fn sequence_written_path(
        &self,
        stmts: &[StmtId],
    ) -> Result<Option<narrowing::ReferencePath>, crate::compiler_error::CompilerFailure> {
        if let Some(path) = self.sequence_binding_path(stmts)? {
            return Ok(Some(path));
        }
        let (receiver, field) = match &self
            .typed_ast
            .try_stmt(*match stmts.last() {
                Some(value) => value,
                None => return Ok(None),
            })
            .map_err(crate::typechecker::arena_failure)?
            .kind
        {
            TypedStmtKind::AssignField { receiver, name, .. } => {
                (*receiver, Some(name.name.clone()))
            }
            TypedStmtKind::AssignIndex { receiver, .. } => (*receiver, None),
            _ => return Ok(None),
        };
        let Some(original) = self.held_temp_source(stmts, receiver)? else {
            return Ok(None);
        };
        let path = self.expr_to_reference_path(
            self.typed_ast
                .try_expr(original)
                .map_err(crate::typechecker::arena_failure)?,
        )?;
        let Some(mut path) = path else {
            return Ok(None);
        };
        if let Some(field) = field {
            path.chain.push(narrowing::PathElem::Field(field));
        }
        Ok(Some(path))
    }

    /// The expression a `hold_in_temp` read in `stmts` was initialized from.
    fn held_temp_source(
        &self,
        stmts: &[StmtId],
        read: ExprId,
    ) -> Result<Option<ExprId>, crate::compiler_error::CompilerFailure> {
        let TypedExprKind::LocalRef { ident, .. } = &self
            .typed_ast
            .try_expr(read)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            return Ok(None);
        };
        stmts
            .iter()
            .map(|&stmt| {
                Ok::<_, crate::compiler_error::CompilerFailure>(
                    match &self
                        .typed_ast
                        .try_stmt(stmt)
                        .map_err(crate::typechecker::arena_failure)?
                        .kind
                    {
                        TypedStmtKind::Const { name, value, .. } if name.name == ident.name => {
                            Some(*value)
                        }
                        _ => None,
                    },
                )
            })
            .find_map(Result::transpose)
            .transpose()
    }
}

/// An index expression and the temporary now holding its value.
struct HeldIndex {
    original: ExprId,
    held: ExprId,
}

/// `env` without the views under a path in `written`.
pub(super) fn forget_writes(env: &mut narrowing::NarrowEnv, written: &[narrowing::ReferencePath]) {
    env.retain(|path, _| !written.iter().any(|written| written.is_prefix_of(path)));
}
