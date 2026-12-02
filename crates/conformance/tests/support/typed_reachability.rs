//! Retained typed-AST nodes, excluding abandoned speculative inference passes.
use interpreter::{
    ClosureBody, ExprId, PostfixTarget, Span, StmtId, TypedAst, TypedChainPart, TypedExprKind,
    TypedStmtKind,
};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Reachable {
    pub expressions: BTreeSet<ExprId>,
    pub statements: BTreeSet<StmtId>,
}

impl Reachable {
    pub fn collect(typed: &TypedAst) -> Self {
        let mut nodes = Self::default();
        for function in &typed.functions {
            nodes.walk_stmt(typed, function.body);
        }
        for &statement in &typed.top_level_statements {
            nodes.walk_stmt(typed, statement);
        }
        for statement in typed.class_body_roots() {
            nodes.walk_stmt(typed, statement);
        }
        for expression in typed.class_field_initializers() {
            nodes.walk_expr(typed, expression);
        }
        nodes
    }

    fn walk_stmt(&mut self, ta: &TypedAst, id: StmtId) {
        if !self.statements.insert(id) {
            return;
        }
        match &ta.try_stmt(id).unwrap().kind {
            TypedStmtKind::Let { value, .. } | TypedStmtKind::Const { value, .. } => {
                self.walk_expr(ta, *value);
            }
            TypedStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.walk_expr(ta, *condition);
                self.walk_stmt(ta, *then_block);
                if let Some(else_block) = else_block {
                    self.walk_stmt(ta, *else_block);
                }
            }
            TypedStmtKind::While { condition, body } => {
                self.walk_expr(ta, *condition);
                self.walk_stmt(ta, *body);
            }
            TypedStmtKind::For {
                init,
                condition,
                update,
                body,
            } => {
                for init in init {
                    self.walk_stmt(ta, *init);
                }
                if let Some(condition) = condition {
                    self.walk_expr(ta, *condition);
                }
                if let Some(update) = update {
                    self.walk_stmt(ta, *update);
                }
                self.walk_stmt(ta, *body);
            }
            TypedStmtKind::ForOf { iter, body, .. } => {
                self.walk_expr(ta, *iter);
                self.walk_stmt(ta, *body);
            }
            TypedStmtKind::DoWhile { body, condition } => {
                self.walk_stmt(ta, *body);
                self.walk_expr(ta, *condition);
            }
            TypedStmtKind::Switch {
                discriminant,
                cases,
                default,
                ..
            } => {
                self.walk_expr(ta, *discriminant);
                for case in cases {
                    self.walk_stmt(ta, case.body);
                }
                if let Some(default) = default {
                    self.walk_stmt(ta, *default);
                }
            }
            TypedStmtKind::Break | TypedStmtKind::Continue | TypedStmtKind::ReboxLocal { .. } => {}
            TypedStmtKind::Return(value) => {
                if let Some(value) = value {
                    self.walk_expr(ta, *value);
                }
            }
            TypedStmtKind::Expr(expr) => self.walk_expr(ta, *expr),
            TypedStmtKind::Block(stmts) => {
                for &stmt in stmts {
                    self.walk_stmt(ta, stmt);
                }
            }
            TypedStmtKind::AssignLocal { value, .. }
            | TypedStmtKind::AssignGlobal { value, .. } => self.walk_expr(ta, *value),
            TypedStmtKind::AssignField {
                receiver, value, ..
            } => {
                self.walk_expr(ta, *receiver);
                self.walk_expr(ta, *value);
            }
            TypedStmtKind::SuperSet { value, .. } => {
                self.walk_expr(ta, *value);
            }
            TypedStmtKind::AssignIndex {
                receiver,
                index,
                value,
                ..
            } => {
                self.walk_expr(ta, *receiver);
                self.walk_expr(ta, *index);
                self.walk_expr(ta, *value);
            }
            TypedStmtKind::NarrowRegion { source, body, .. } => {
                self.walk_expr(ta, *source);
                self.walk_stmt(ta, *body);
            }
            TypedStmtKind::Throw { value } => self.walk_expr(ta, *value),
            TypedStmtKind::Try {
                body,
                catches,
                finally,
            } => {
                self.walk_stmt(ta, *body);
                for clause in catches {
                    self.walk_stmt(ta, clause.body);
                }
                if let Some(finally) = finally {
                    self.walk_stmt(ta, *finally);
                }
            }
        }
    }

    fn walk_expr(&mut self, ta: &TypedAst, id: ExprId) {
        if !self.expressions.insert(id) {
            return;
        }
        let expr = ta.try_expr(id).unwrap();
        let span = expr.span;
        match &expr.kind {
            TypedExprKind::Call { args, .. }
            | TypedExprKind::VirtualCall { args, .. }
            | TypedExprKind::SuperCtorCall { args, .. }
            | TypedExprKind::SuperMethodCall { args, .. }
            | TypedExprKind::IntrinsicCall { args, .. } => {
                for &arg in args {
                    self.walk_expr(ta, arg);
                }
                self.walk_authored_call_arguments(ta, span);
            }
            TypedExprKind::CallClosure {
                receiver,
                type_args: _,
                callee,
                args,
            } => {
                self.walk_expr(ta, *callee);
                if let Some(receiver) = receiver {
                    self.walk_expr(ta, *receiver);
                }
                for &arg in args {
                    self.walk_expr(ta, arg);
                }
                self.walk_authored_call_arguments(ta, span);
            }
            TypedExprKind::GenericCall { args, .. } => {
                for arg in args {
                    self.walk_expr(ta, arg.expr);
                }
                self.walk_authored_call_arguments(ta, span);
            }
            TypedExprKind::Closure { body, .. } => match *body {
                ClosureBody::Expr(expr) => self.walk_expr(ta, expr),
                ClosureBody::Block(stmt) => self.walk_stmt(ta, stmt),
            },
            TypedExprKind::Binary { lhs, rhs, .. } => {
                self.walk_expr(ta, *lhs);
                self.walk_expr(ta, *rhs);
            }
            TypedExprKind::EffectThen { effect, result } => {
                self.walk_expr(ta, *effect);
                self.walk_expr(ta, *result);
            }
            TypedExprKind::Sequence { stmts, result } => {
                for &stmt in stmts {
                    self.walk_stmt(ta, stmt);
                }
                self.walk_expr(ta, *result);
            }
            TypedExprKind::Unary { operand, .. }
            | TypedExprKind::TypeofTag { value: operand, .. }
            | TypedExprKind::InstanceOf { value: operand, .. }
            | TypedExprKind::NonNullAssert { value: operand }
            | TypedExprKind::InstantiateFunction { value: operand, .. } => {
                self.walk_expr(ta, *operand);
            }
            TypedExprKind::MethodCall { receiver, args, .. } => {
                self.walk_expr(ta, *receiver);
                for &arg in args {
                    self.walk_expr(ta, arg);
                }
                self.walk_authored_call_arguments(ta, span);
            }
            TypedExprKind::GenericMethodCall { receiver, args, .. } => {
                self.walk_expr(ta, *receiver);
                for arg in args {
                    self.walk_expr(ta, arg.expr);
                }
                self.walk_authored_call_arguments(ta, span);
            }
            TypedExprKind::ObjectLiteral { members, .. } => {
                for member in members {
                    self.walk_expr(ta, member.expr_id());
                }
            }
            TypedExprKind::ArrayLiteral { elements, .. } => {
                for elem in elements {
                    self.walk_expr(ta, elem.expr_id());
                }
            }
            TypedExprKind::TupleLiteral { elements, .. } => {
                for &elem in elements {
                    self.walk_expr(ta, elem);
                }
            }
            TypedExprKind::FieldAccess { receiver, .. }
            | TypedExprKind::DeleteField { receiver, .. }
            | TypedExprKind::InterfacePropertyAccess { receiver, .. } => {
                self.walk_expr(ta, *receiver);
            }
            TypedExprKind::IndexAccess { receiver, index } => {
                self.walk_expr(ta, *receiver);
                self.walk_expr(ta, *index);
            }
            TypedExprKind::Narrowed { source, inner, .. } => {
                self.walk_expr(ta, *source);
                self.walk_expr(ta, *inner);
            }
            TypedExprKind::Ternary { cond, then_, else_ } => {
                self.walk_expr(ta, *cond);
                self.walk_expr(ta, *then_);
                self.walk_expr(ta, *else_);
            }
            TypedExprKind::NullishCoalesce { lhs, rhs } => {
                self.walk_expr(ta, *lhs);
                self.walk_expr(ta, *rhs);
            }
            TypedExprKind::OptionalChain { base, parts } => {
                self.walk_expr(ta, *base);
                for part in parts {
                    match part {
                        TypedChainPart::Index { idx, .. } => self.walk_expr(ta, *idx),
                        TypedChainPart::Call { args, span, .. }
                        | TypedChainPart::MethodCall { args, span, .. } => {
                            for &arg in args {
                                self.walk_expr(ta, arg);
                            }
                            self.walk_authored_call_arguments(ta, *span);
                        }
                        TypedChainPart::Field { .. }
                        | TypedChainPart::InterfaceProperty { .. }
                        | TypedChainPart::NonNull { .. }
                        | TypedChainPart::Constraint { .. } => {}
                    }
                }
            }
            TypedExprKind::PostfixUnary { target, .. } => match target {
                PostfixTarget::Field { receiver, .. } => self.walk_expr(ta, *receiver),
                PostfixTarget::Index {
                    receiver, index, ..
                } => {
                    self.walk_expr(ta, *receiver);
                    self.walk_expr(ta, *index);
                }
                PostfixTarget::Local { .. } | PostfixTarget::Global { .. } => {}
            },
            TypedExprKind::Cast { value, .. } => self.walk_expr(ta, *value),
            TypedExprKind::Number(_)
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
            | TypedExprKind::NumberEnumMember { .. }
            | TypedExprKind::StringEnumMember { .. } => {}
        }
    }

    fn walk_authored_call_arguments(&mut self, ta: &TypedAst, span: Span) {
        let Some(authored) = ta.authored_call_arguments(span) else {
            return;
        };
        for elem in authored {
            self.walk_expr(ta, elem.expr_id());
        }
    }
}
