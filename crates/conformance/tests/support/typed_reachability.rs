//! Retained typed-AST nodes, excluding abandoned speculative inference passes,
//! and the same-span lowering pieces and held optional-chain steps that the
//! conformance runner must distinguish from authored expressions.
use std::collections::BTreeSet;

use interpreter::{
    BinOp, ClosureBody, ExprId, Intrinsic, Member, PostfixTarget, Span, StmtId, Type, TypedAst,
    TypedChainPart, TypedExpr, TypedExprKind, TypedObjectMember, TypedStmtKind,
};

#[derive(Default)]
pub(super) struct Reachable {
    pub expressions: BTreeSet<ExprId>,
    pub statements: BTreeSet<StmtId>,
    /// Lowering-synthesized expressions (such as a `Narrowed`'s same-span
    /// `source`, a `#` temporary read, a held optional chain's `Ternary`, a
    /// `switch` case comparison, or a same-span lowering `Cast` / argument)
    /// that must not shadow or replace authored source expressions.
    pub inner: BTreeSet<ExprId>,
    /// Intermediate expressions inside a held optional chain (`#chain_*`
    /// temporary + ternary short-circuit) whose tree type is the non-nullish
    /// step type while TypeScript widens the chain step with `| undefined`.
    pub held_chain_steps: BTreeSet<ExprId>,
}

enum Work {
    Stmt(StmtId),
    Expr(ExprId),
}

impl Reachable {
    pub fn collect(typed: &TypedAst) -> Self {
        let mut nodes = Self::default();
        let mut work: Vec<Work> = Vec::new();
        for function in &typed.functions {
            work.push(Work::Stmt(function.body));
        }
        for &statement in &typed.top_level_statements {
            work.push(Work::Stmt(statement));
        }
        for statement in typed.class_body_roots() {
            work.push(Work::Stmt(statement));
        }
        for expression in typed.class_field_initializers() {
            work.push(Work::Expr(expression));
        }
        nodes.drain(typed, &mut work);
        nodes.mark_unreached_lowering_pieces(typed);
        nodes.collect_held_chains(typed);
        nodes
    }

    fn drain(&mut self, typed: &TypedAst, work: &mut Vec<Work>) {
        while let Some(next) = work.pop() {
            match next {
                Work::Stmt(id) => self.walk_stmt(typed, id, work),
                Work::Expr(id) => self.walk_expr(typed, id, work),
            }
        }
    }

    fn walk_stmt(&mut self, ta: &TypedAst, id: StmtId, work: &mut Vec<Work>) {
        if !self.statements.insert(id) {
            return;
        }
        let Ok(stmt) = ta.try_stmt(id) else {
            return;
        };
        match &stmt.kind {
            TypedStmtKind::Switch { cases, .. } => {
                for case in cases {
                    for comparison in case.label_comparisons() {
                        // A `switch` case comparison shares the case label's span
                        // with boolean type; keep the label expression, not the
                        // synthesized equality check.
                        self.inner.insert(comparison);
                    }
                }
            }
            TypedStmtKind::AssignIndex { index, .. } => {
                self.mark_synthesized_key(ta, *index);
            }
            _ => {}
        }
        work.extend(statement_children(&stmt.kind));
    }

    fn walk_expr(&mut self, ta: &TypedAst, id: ExprId, work: &mut Vec<Work>) {
        if !self.expressions.insert(id) {
            return;
        }
        let Ok(expr) = ta.try_expr(id) else {
            return;
        };
        self.mark_expr_lowering_pieces(ta, id, expr);
        let span = expr.span;
        let mut calls = Vec::new();
        match &expr.kind {
            TypedExprKind::Call { .. }
            | TypedExprKind::VirtualCall { .. }
            | TypedExprKind::SuperCtorCall { .. }
            | TypedExprKind::SuperMethodCall { .. }
            | TypedExprKind::IntrinsicCall { .. }
            | TypedExprKind::CallClosure { .. }
            | TypedExprKind::GenericCall { .. }
            | TypedExprKind::MethodCall { .. }
            | TypedExprKind::GenericMethodCall { .. } => {
                calls.push(span);
            }
            TypedExprKind::OptionalChain { parts, .. } => {
                for part in parts {
                    if let TypedChainPart::Call { args, span, .. }
                    | TypedChainPart::MethodCall { args, span, .. } = part
                    {
                        for &arg in args {
                            if same_span(ta, arg, *span) {
                                self.inner.insert(arg);
                            }
                        }
                        calls.push(*span);
                    }
                }
            }
            _ => {}
        }
        work.extend(expr_children(&expr.kind));
        for call_span in calls {
            if let Some(authored) = ta.authored_call_arguments(call_span) {
                for elem in authored {
                    work.push(Work::Expr(elem.expr_id()));
                }
            }
        }
    }

    /// Marks lowering-synthesized pieces directly owned by `expr`.
    fn mark_expr_lowering_pieces(&mut self, ta: &TypedAst, id: ExprId, expr: &TypedExpr) {
        let span = expr.span;
        if is_temporary_ref(&expr.kind) {
            self.inner.insert(id);
        }
        if mark_implicit_string_conversion(ta, id, expr, &mut self.inner) {
            return;
        }
        match &expr.kind {
            TypedExprKind::Narrowed { source, .. } => {
                // Both per-read `Narrowed` (`source` = declared-type slot load)
                // and branch `Narrowed` (`source` = synthesized path read at the
                // branch's span) put a non-authored read in `source`.
                if same_span(ta, *source, span) {
                    self.inner.insert(*source);
                }
            }
            TypedExprKind::Cast {
                value, target_ty, ..
            } => {
                if same_span(ta, *value, span) && is_conversion_of_a_read(ta, *value, target_ty) {
                    self.inner.insert(id);
                }
            }
            TypedExprKind::Call { .. }
            | TypedExprKind::VirtualCall { .. }
            | TypedExprKind::SuperCtorCall { .. }
            | TypedExprKind::SuperMethodCall { .. }
            | TypedExprKind::IntrinsicCall { .. }
            | TypedExprKind::CallClosure { .. }
            | TypedExprKind::GenericCall { .. }
            | TypedExprKind::MethodCall { .. }
            | TypedExprKind::GenericMethodCall { .. } => {
                // Arguments synthesized at the call's span (packed rest array,
                // default `undefined`) are lowering pieces, not authored args.
                for arg in call_arguments(&expr.kind) {
                    if same_span(ta, arg, span) {
                        self.inner.insert(arg);
                    }
                }
                // A receiver/callee cast sharing the call's span is a lowering
                // coercion around the receiver, not the call result.
                for operand in call_operands(&expr.kind) {
                    self.mark_same_span_cast(ta, operand, span);
                }
            }
            TypedExprKind::FieldAccess { receiver, .. }
            | TypedExprKind::InterfacePropertyAccess { receiver, .. } => {
                self.mark_same_span_cast(ta, *receiver, span);
            }
            TypedExprKind::IndexAccess { receiver, index } => {
                self.mark_same_span_cast(ta, *receiver, span);
                if same_span(ta, *index, span)
                    && ta
                        .try_expr(*index)
                        .is_ok_and(|idx| matches!(idx.kind, TypedExprKind::String(_)))
                {
                    self.inner.insert(*index);
                }
            }
            TypedExprKind::Binary {
                op: BinOp::Add,
                lhs,
                rhs,
            } => {
                // Template literal concatenation lowers to nested `Add` nodes
                // sharing the template's span; keep only the outermost `Add`.
                for child in [*lhs, *rhs] {
                    if same_span(ta, child, span)
                        && ta.try_expr(child).is_ok_and(|c| {
                            matches!(
                                c.kind,
                                TypedExprKind::Binary { op: BinOp::Add, .. }
                                    | TypedExprKind::String(_)
                            )
                        })
                    {
                        self.inner.insert(child);
                    }
                }
            }
            TypedExprKind::ObjectLiteral { members, .. } => {
                for member in members {
                    if let TypedObjectMember::Computed { key, .. } = member {
                        self.mark_synthesized_key(ta, *key);
                    }
                }
            }
            _ => {}
        }
    }

    fn mark_same_span_cast(&mut self, ta: &TypedAst, id: ExprId, span: Span) {
        if ta
            .try_expr(id)
            .is_ok_and(|expr| expr.span == span && matches!(expr.kind, TypedExprKind::Cast { .. }))
        {
            self.inner.insert(id);
        }
    }

    /// Marks lowering pieces owned by unreachable expressions (such as in
    /// programs with errors or constant-folded fallback nodes) without ever
    /// marking a reached expression as inner.
    fn mark_unreached_lowering_pieces(&mut self, ta: &TypedAst) {
        let mut extra = BTreeSet::new();
        for i in 0..ta.exprs_len() {
            let Ok(index) = u32::try_from(i) else { break };
            let id = ExprId(index);
            if self.expressions.contains(&id) {
                continue;
            }
            let Ok(expr) = ta.try_expr(id) else {
                continue;
            };
            if is_temporary_ref(&expr.kind) {
                extra.insert(id);
            }
            match &expr.kind {
                TypedExprKind::Narrowed { source, .. } if same_span(ta, *source, expr.span) => {
                    extra.insert(*source);
                }
                TypedExprKind::Cast {
                    value, target_ty, ..
                } if same_span(ta, *value, expr.span)
                    && is_conversion_of_a_read(ta, *value, target_ty) =>
                {
                    extra.insert(id);
                }
                _ => {
                    mark_implicit_string_conversion(ta, id, expr, &mut extra);
                }
            }
        }
        self.inner.extend(
            extra
                .into_iter()
                .filter(|id| !self.expressions.contains(id)),
        );
    }

    /// Marks a property-key string literal synthesized for a non-literal key
    /// (such as `{ ...b1, z: 55 }` lowered via an indexed assignment for `z`).
    fn mark_synthesized_key(&mut self, ta: &TypedAst, key: ExprId) {
        if let Ok(expr) = ta.try_expr(key)
            && let TypedExprKind::String(value) = &expr.kind
            && !value.is_empty()
            && usize::try_from(expr.span.end.saturating_sub(expr.span.start))
                .is_ok_and(|len| len == value.len())
        {
            // A string literal in source always has 2 quote bytes longer than
            // its unescaped identifier value; equal span length means the source
            // wrote the bare property name, not a string literal.
            self.inner.insert(key);
        }
    }

    /// Identifies held optional chains (`Sequence { const #chain_n = tested;
    /// cond ? absent : rest }`):
    /// - Marks the short-circuit `Ternary`, its nullish `cond` subtree, and any
    ///   same-span `Narrowed`/`Cast` view directly on `#chain_n` as `inner` so
    ///   they never shadow the tested receiver (including non-identifier
    ///   receivers like `o.a?.b`) or the outer `Sequence`.
    /// - Records intermediate chain steps rooted at `#chain_n` (including
    ///   intermediate `NonNullAssert` like `o2?.b!` in `o2?.b!.c` and
    ///   `InstantiateFunction` like `o?.fn<number>(1)`) in `held_chain_steps`
    ///   so the runner widens them with `| undefined`.
    fn collect_held_chains(&mut self, typed: &TypedAst) {
        let mut chain_temps: BTreeSet<String> = BTreeSet::new();
        for i in 0..typed.exprs_len() {
            let Ok(index) = u32::try_from(i) else { break };
            let seq_id = ExprId(index);
            let Ok(seq_expr) = typed.try_expr(seq_id) else {
                continue;
            };
            let TypedExprKind::Sequence { stmts, result } = &seq_expr.kind else {
                continue;
            };
            let mut declared_chains: Vec<String> = Vec::new();
            for &stmt_id in stmts {
                let Ok(stmt) = typed.try_stmt(stmt_id) else {
                    continue;
                };
                match &stmt.kind {
                    TypedStmtKind::Const { name, .. }
                    | TypedStmtKind::Let { name, .. }
                    | TypedStmtKind::AssignGlobal { ident: name, .. }
                        if name.name.starts_with("#chain_") =>
                    {
                        declared_chains.push(name.name.clone());
                    }
                    _ => {}
                }
            }
            if declared_chains.is_empty() {
                continue;
            }
            let Ok(res_expr) = typed.try_expr(*result) else {
                continue;
            };
            if let TypedExprKind::Ternary { cond, then_, else_ } = &res_expr.kind {
                // The short-circuit ternary and its nullish test (`cond`) may
                // share the tested receiver's span or the outer chain's span;
                // keep the tested receiver and the outer `Sequence`, never the
                // ternary or its condition.
                self.inner.insert(*result);
                mark_expr_subtree_inner(typed, *cond, &mut self.inner);
                chain_temps.extend(declared_chains);
                // `this.method?.()` of a `void` method lowers its `Sequence` at `Type::Void`
                // while TypeScript types the optional call `void | undefined`.
                let has_undefined_branch = [*then_, *else_].into_iter().any(|branch| {
                    typed
                        .try_expr(branch)
                        .is_ok_and(|b| matches!(b.kind, TypedExprKind::Undefined))
                });
                if has_undefined_branch && matches!(seq_expr.ty.peel(), Type::Void) {
                    self.held_chain_steps.insert(seq_id);
                }
            }
        }
        if chain_temps.is_empty() {
            return;
        }
        // Expression IDs are created bottom-up (operands before holders), so one
        // forward pass propagates chain-step status from `#chain_*` reads to
        // every member/index/call/non-null step chained onto them.
        let mut chain_rooted: BTreeSet<ExprId> = BTreeSet::new();
        let mut temp_views: BTreeSet<ExprId> = BTreeSet::new();
        for i in 0..typed.exprs_len() {
            let Ok(index) = u32::try_from(i) else { break };
            let id = ExprId(index);
            let Ok(expr) = typed.try_expr(id) else {
                continue;
            };
            let is_temp_read = match &expr.kind {
                TypedExprKind::LocalRef { ident, .. } => chain_temps.contains(&ident.name),
                TypedExprKind::LocalNarrowRef { binding, path } => {
                    chain_temps.contains(&binding.name)
                        || (path.chain.is_empty() && chain_temps.contains(&path.root.render()))
                }
                TypedExprKind::GlobalRef { name, .. } => chain_temps.contains(&name.name),
                _ => false,
            };
            if is_temp_read {
                chain_rooted.insert(id);
                temp_views.insert(id);
                continue;
            }
            // A narrowed property/index path rooted at `#chain_*` (e.g. `#chain_0.a`)
            // is itself an intermediate chain step, not a view of the bare receiver.
            if let TypedExprKind::LocalNarrowRef { path, .. } = &expr.kind
                && !path.chain.is_empty()
                && chain_temps.contains(&path.root.render())
            {
                chain_rooted.insert(id);
                self.held_chain_steps.insert(id);
                continue;
            }
            let chain_operand = match &expr.kind {
                TypedExprKind::FieldAccess { receiver, .. }
                | TypedExprKind::InterfacePropertyAccess { receiver, .. }
                | TypedExprKind::IndexAccess { receiver, .. }
                | TypedExprKind::MethodCall { receiver, .. }
                | TypedExprKind::GenericMethodCall { receiver, .. } => Some(*receiver),
                TypedExprKind::CallClosure { callee, .. } => Some(*callee),
                TypedExprKind::NonNullAssert { value }
                | TypedExprKind::InstantiateFunction { value, .. }
                | TypedExprKind::Cast {
                    value, check: None, ..
                } => Some(*value),
                TypedExprKind::Narrowed { source, .. } => Some(*source),
                _ => None,
            };
            let Some(operand) = chain_operand else {
                continue;
            };
            if !chain_rooted.contains(&operand) {
                continue;
            }
            chain_rooted.insert(id);
            // A same-span `Narrowed`/`Cast` directly on `#chain_*` (or another
            // receiver view) is the tested receiver's non-nullish view inside
            // the non-absent branch; mark it `inner` so it never shadows the
            // authored tested receiver (e.g. `o.a` in `o.a?.b`).
            let is_receiver_view = temp_views.contains(&operand)
                && same_span(typed, operand, expr.span)
                && matches!(
                    expr.kind,
                    TypedExprKind::Narrowed { .. } | TypedExprKind::Cast { .. }
                );
            if is_receiver_view {
                temp_views.insert(id);
                self.inner.insert(id);
            } else {
                self.held_chain_steps.insert(id);
            }
        }
    }
}

/// Marks `root` and every expression reachable from it as `inner`.
fn mark_expr_subtree_inner(ta: &TypedAst, root: ExprId, inner: &mut BTreeSet<ExprId>) {
    let mut visited_stmts = BTreeSet::new();
    let mut visited_exprs = BTreeSet::new();
    let mut stack = vec![Work::Expr(root)];
    while let Some(item) = stack.pop() {
        match item {
            Work::Stmt(stmt_id) => {
                if !visited_stmts.insert(stmt_id) {
                    continue;
                }
                let Ok(stmt) = ta.try_stmt(stmt_id) else {
                    continue;
                };
                stack.extend(statement_children(&stmt.kind));
            }
            Work::Expr(id) => {
                if !visited_exprs.insert(id) {
                    continue;
                }
                inner.insert(id);
                let Ok(expr) = ta.try_expr(id) else {
                    continue;
                };
                stack.extend(expr_children(&expr.kind));
            }
        }
    }
}

/// Implicit property-key/interpolation string conversions share their operand's
/// span; mark the wrapper (and any synthesized radix argument) as `inner` so the
/// authored operand is compared instead.
fn mark_implicit_string_conversion(
    ta: &TypedAst,
    id: ExprId,
    expr: &TypedExpr,
    inner: &mut BTreeSet<ExprId>,
) -> bool {
    let span = expr.span;
    match &expr.kind {
        TypedExprKind::IntrinsicCall {
            kind: Intrinsic::ToString,
            args,
        } if args.len() == 1 && same_span(ta, args[0], span) => {
            inner.insert(id);
            true
        }
        TypedExprKind::MethodCall {
            receiver,
            member: Member::Named(name),
            args,
            ..
        } if name.name == "toString" && name.span == span && same_span(ta, *receiver, span) => {
            inner.insert(id);
            inner.extend(args.iter().copied());
            true
        }
        _ => false,
    }
}

fn same_span(ta: &TypedAst, id: ExprId, span: Span) -> bool {
    ta.try_expr(id).is_ok_and(|expr| expr.span == span)
}

fn is_temporary_ref(kind: &TypedExprKind) -> bool {
    match kind {
        TypedExprKind::LocalRef { ident, .. } => ident.name.starts_with('#'),
        TypedExprKind::LocalNarrowRef { binding, path } => {
            binding.name.starts_with("#chain_")
                || (path.chain.is_empty() && path.root.render().starts_with('#'))
        }
        TypedExprKind::GlobalRef { name, .. } => name.name.starts_with('#'),
        _ => false,
    }
}

/// Whether a cast of `value` to `target_ty` is a conversion the lowering
/// writes of a read (a narrowed read, a generic value viewed at its
/// constraint, or a union-of-functions callee cast to one signature), so the
/// read itself is the source expression.
fn is_conversion_of_a_read(ta: &TypedAst, value: ExprId, target_ty: &Type) -> bool {
    let Ok(held) = ta.try_expr(value) else {
        return false;
    };
    let narrowed = matches!(held.kind, TypedExprKind::Narrowed { .. });
    let read = matches!(
        held.kind,
        TypedExprKind::LocalRef { .. }
            | TypedExprKind::LocalNarrowRef { .. }
            | TypedExprKind::GlobalRef { .. }
            | TypedExprKind::FieldAccess { .. }
            | TypedExprKind::InterfacePropertyAccess { .. }
            | TypedExprKind::IndexAccess { .. }
            | TypedExprKind::NonNullAssert { .. }
    );
    let refined = read && matches!(target_ty, Type::Refined { .. });
    let union_call_sig = matches!(target_ty.peel(), Type::Function { .. })
        && matches!(
            held.ty.peel(),
            Type::Union(members)
                if members.iter().all(|member| matches!(member.peel(), Type::Function { .. }))
        );
    narrowed || refined || union_call_sig
}

fn statement_children(kind: &TypedStmtKind) -> Vec<Work> {
    let expr = Work::Expr;
    match kind {
        TypedStmtKind::Let { value, .. }
        | TypedStmtKind::Const { value, .. }
        | TypedStmtKind::Expr(value)
        | TypedStmtKind::AssignLocal { value, .. }
        | TypedStmtKind::AssignGlobal { value, .. }
        | TypedStmtKind::SuperSet { value, .. }
        | TypedStmtKind::Throw { value } => vec![expr(*value)],
        TypedStmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            let mut children = vec![expr(*condition), Work::Stmt(*then_block)];
            children.extend(else_block.map(Work::Stmt));
            children
        }
        TypedStmtKind::While { condition, body } => vec![expr(*condition), Work::Stmt(*body)],
        TypedStmtKind::For {
            init,
            condition,
            update,
            body,
        } => {
            let mut children: Vec<Work> = init.iter().map(|&init| Work::Stmt(init)).collect();
            children.extend(condition.map(expr));
            children.extend(update.map(Work::Stmt));
            children.push(Work::Stmt(*body));
            children
        }
        TypedStmtKind::ForOf { iter, body, .. } => vec![expr(*iter), Work::Stmt(*body)],
        TypedStmtKind::DoWhile { body, condition } => vec![Work::Stmt(*body), expr(*condition)],
        TypedStmtKind::Switch {
            discriminant,
            cases,
            default,
            ..
        } => {
            let mut children = vec![expr(*discriminant)];
            for case in cases {
                children.extend(case.label_comparisons().map(expr));
                children.push(Work::Stmt(case.body));
            }
            children.extend(default.map(Work::Stmt));
            children
        }
        TypedStmtKind::AssignIndex {
            receiver,
            index,
            value,
            ..
        } => vec![expr(*receiver), expr(*index), expr(*value)],
        TypedStmtKind::Break | TypedStmtKind::Continue | TypedStmtKind::ReboxLocal { .. } => {
            Vec::new()
        }
        TypedStmtKind::Return(value) => value.map(expr).into_iter().collect(),
        TypedStmtKind::Block(stmts) => stmts.iter().map(|&stmt| Work::Stmt(stmt)).collect(),
        TypedStmtKind::AssignField {
            receiver, value, ..
        } => vec![expr(*receiver), expr(*value)],
        TypedStmtKind::NarrowRegion { source, body, .. } => {
            vec![expr(*source), Work::Stmt(*body)]
        }
        TypedStmtKind::Try {
            body,
            catches,
            finally,
        } => {
            let mut children = vec![Work::Stmt(*body)];
            children.extend(catches.iter().map(|clause| Work::Stmt(clause.body)));
            children.extend(finally.map(Work::Stmt));
            children
        }
    }
}

fn expr_children(kind: &TypedExprKind) -> Vec<Work> {
    let expr = Work::Expr;
    match kind {
        TypedExprKind::Binary { lhs, rhs, .. }
        | TypedExprKind::NullishCoalesce { lhs, rhs }
        | TypedExprKind::EffectThen {
            effect: lhs,
            result: rhs,
        }
        | TypedExprKind::IndexAccess {
            receiver: lhs,
            index: rhs,
        }
        | TypedExprKind::Narrowed {
            source: lhs,
            inner: rhs,
            ..
        }
        | TypedExprKind::PostfixUnary {
            target:
                PostfixTarget::Index {
                    receiver: lhs,
                    index: rhs,
                    ..
                },
            ..
        } => vec![expr(*lhs), expr(*rhs)],
        TypedExprKind::Unary { operand, .. }
        | TypedExprKind::TypeofTag { value: operand, .. }
        | TypedExprKind::InstanceOf { value: operand, .. }
        | TypedExprKind::NonNullAssert { value: operand }
        | TypedExprKind::InstantiateFunction { value: operand, .. }
        | TypedExprKind::Cast { value: operand, .. }
        | TypedExprKind::FieldAccess {
            receiver: operand, ..
        }
        | TypedExprKind::DeleteField {
            receiver: operand, ..
        }
        | TypedExprKind::InterfacePropertyAccess {
            receiver: operand, ..
        }
        | TypedExprKind::PostfixUnary {
            target: PostfixTarget::Field {
                receiver: operand, ..
            },
            ..
        } => vec![expr(*operand)],
        TypedExprKind::ObjectLiteral { members, .. } => members
            .iter()
            .copied()
            .flat_map(TypedObjectMember::expressions)
            .map(expr)
            .collect(),
        TypedExprKind::ArrayLiteral { elements, .. } => {
            elements.iter().map(|elem| expr(elem.expr_id())).collect()
        }
        TypedExprKind::TupleLiteral { elements, .. } => {
            elements.iter().copied().map(expr).collect()
        }
        TypedExprKind::Ternary { cond, then_, else_ } => {
            vec![expr(*cond), expr(*then_), expr(*else_)]
        }
        TypedExprKind::Call { .. }
        | TypedExprKind::VirtualCall { .. }
        | TypedExprKind::SuperCtorCall { .. }
        | TypedExprKind::SuperMethodCall { .. }
        | TypedExprKind::IntrinsicCall { .. }
        | TypedExprKind::CallClosure { .. }
        | TypedExprKind::GenericCall { .. }
        | TypedExprKind::MethodCall { .. }
        | TypedExprKind::GenericMethodCall { .. } => call_operands(kind)
            .into_iter()
            .chain(call_arguments(kind))
            .map(expr)
            .collect(),
        TypedExprKind::Closure { body, .. } => match *body {
            ClosureBody::Expr(id) => vec![expr(id)],
            ClosureBody::Block(id) => vec![Work::Stmt(id)],
        },
        TypedExprKind::Sequence { stmts, result } => stmts
            .iter()
            .copied()
            .map(Work::Stmt)
            .chain(std::iter::once(expr(*result)))
            .collect(),
        TypedExprKind::OptionalChain { base, parts } => {
            let mut children = vec![expr(*base)];
            for part in parts {
                match part {
                    TypedChainPart::Index { idx, .. } => children.push(expr(*idx)),
                    TypedChainPart::Call { args, .. } | TypedChainPart::MethodCall { args, .. } => {
                        children.extend(args.iter().copied().map(expr));
                    }
                    TypedChainPart::Field { .. }
                    | TypedChainPart::InterfaceProperty { .. }
                    | TypedChainPart::NonNull { .. }
                    | TypedChainPart::Constraint { .. } => {}
                }
            }
            children
        }
        TypedExprKind::PostfixUnary {
            target: PostfixTarget::Local { .. } | PostfixTarget::Global { .. },
            ..
        }
        | TypedExprKind::Number(_)
        | TypedExprKind::BigInt(_)
        | TypedExprKind::String(_)
        | TypedExprKind::Boolean(_)
        | TypedExprKind::Null
        | TypedExprKind::Undefined
        | TypedExprKind::This
        | TypedExprKind::SuperGet { .. }
        | TypedExprKind::Regex { .. }
        | TypedExprKind::TemplateObject { .. }
        | TypedExprKind::LocalRef { .. }
        | TypedExprKind::LocalNarrowRef { .. }
        | TypedExprKind::GlobalRef { .. }
        | TypedExprKind::FunctionRef { .. }
        | TypedExprKind::ClassValue { .. }
        | TypedExprKind::PrivateStaticDefined { .. }
        | TypedExprKind::NumberEnumMember { .. }
        | TypedExprKind::StringEnumMember { .. } => Vec::new(),
    }
}

fn call_operands(kind: &TypedExprKind) -> Vec<ExprId> {
    match kind {
        TypedExprKind::CallClosure {
            receiver, callee, ..
        } => std::iter::once(*callee).chain(*receiver).collect(),
        TypedExprKind::MethodCall { receiver, .. }
        | TypedExprKind::GenericMethodCall { receiver, .. } => vec![*receiver],
        _ => Vec::new(),
    }
}

fn call_arguments(kind: &TypedExprKind) -> Vec<ExprId> {
    match kind {
        TypedExprKind::Call { args, .. }
        | TypedExprKind::VirtualCall { args, .. }
        | TypedExprKind::SuperCtorCall { args, .. }
        | TypedExprKind::SuperMethodCall { args, .. }
        | TypedExprKind::IntrinsicCall { args, .. }
        | TypedExprKind::CallClosure { args, .. }
        | TypedExprKind::MethodCall { args, .. } => args.clone(),
        TypedExprKind::GenericCall { args, .. } | TypedExprKind::GenericMethodCall { args, .. } => {
            args.iter().map(|arg| arg.expr).collect()
        }
        _ => Vec::new(),
    }
}
