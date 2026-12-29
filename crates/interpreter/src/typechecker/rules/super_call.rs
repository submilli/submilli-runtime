//! Super-call rule: a subclass constructor must run `super(...)` on every path
//! that returns or reaches its end. Otherwise the instance is built without the
//! parent constructor and its fields read as `null`/`0` at the WasmGC level,
//! where JavaScript would throw a `ReferenceError`.
//!
//! Inference reports a constructor with no `super(...)` at all, and one whose
//! call isn't a statement of its own; this rule reports one whose call statement
//! some path skips. It is conservative: a call inside a loop's body or a `switch`
//! case doesn't count as made, and one in a `for` loop's update counts only when
//! the loop provably reaches it, so the rule never accepts a constructor that can
//! skip it. A loop that reaches the call again throws there, as JavaScript does.

use std::collections::BTreeMap;

use crate::compiler_error::CompilerFailure;
use crate::{
    BinOp, Diagnostic, ExprId, Severity, Span, StmtId, TypedAst, TypedExpr, TypedExprKind,
    TypedStmt, TypedStmtKind, TypedTypeDecl,
};

pub(super) fn run(ta: &TypedAst, diags: &mut Vec<Diagnostic>) -> Result<(), CompilerFailure> {
    for decl in &ta.types {
        let TypedTypeDecl::Class(class) = decl else {
            continue;
        };
        let (Some(_), Some(ctor)) = (&class.extends, &class.constructor) else {
            continue;
        };
        let mut walk = SuperCallWalk::default();
        let end = walk.walk(ta, ctor.body, false)?;
        if !walk.has_super_call_statement {
            continue;
        }
        for span in walk.early_returns {
            diags.push(skipped_super_call(
                span,
                "this `return` can run before `super(...)`",
            ));
        }
        if end.can_finish_without_super() {
            let body = ta
                .try_stmt(ctor.body)
                .map_err(crate::typechecker::arena_failure)?;
            diags.push(skipped_super_call(
                body.span,
                "this constructor can finish without calling `super(...)`",
            ));
        }
    }
    Ok(())
}

fn skipped_super_call(span: Span, message: &str) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        span,
        message: format!("a subclass constructor must call `super(...)` on every path: {message}"),
        help: vec!["call `super(...)` unconditionally, before any `return`".to_string()],
        notes: vec![],
    }
}

/// How a statement's paths leave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Completion {
    /// No path completes normally: each returns, throws, breaks or continues.
    Abrupt,
    /// Some path completes normally; `super_called` if `super(...)` has run on
    /// every one that does.
    Normal { super_called: bool },
}

impl Completion {
    /// The completion of two alternative paths: `super(...)` has run only if it
    /// has on both, and a path that doesn't complete doesn't constrain the other.
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Normal { super_called: a }, Self::Normal { super_called: b }) => Self::Normal {
                super_called: a && b,
            },
            (only, Self::Abrupt) | (Self::Abrupt, only) => only,
        }
    }

    /// The completion of `self` followed by `next`, which runs whichever way
    /// `self` completes (a `finally`): abrupt if either is, and `super(...)`
    /// has run if it did in either.
    fn then(self, next: Self) -> Self {
        match (self, next) {
            (Self::Normal { super_called: a }, Self::Normal { super_called: b }) => Self::Normal {
                super_called: a || b,
            },
            (Self::Abrupt, _) | (_, Self::Abrupt) => Self::Abrupt,
        }
    }

    fn can_finish_without_super(self) -> bool {
        self == Self::Normal {
            super_called: false,
        }
    }
}

/// One constructor body's walk, collecting what the rule reports.
#[derive(Default)]
struct SuperCallWalk {
    has_super_call_statement: bool,
    /// `return`s reached on some path before `super(...)` ran.
    early_returns: Vec<Span>,
    /// The locals known to hold a number at this point: those whose
    /// declarations, with nothing else between, lead up to it.
    known_numbers: BTreeMap<String, f64>,
}

impl SuperCallWalk {
    /// Walk `id`, entered with `super_called` telling whether `super(...)` has
    /// run on every path so far.
    fn walk(
        &mut self,
        ta: &TypedAst,
        id: StmtId,
        super_called: bool,
    ) -> Result<Completion, CompilerFailure> {
        let stmt = ta.try_stmt(id).map_err(crate::typechecker::arena_failure)?;
        if let TypedStmtKind::Let { name, value, .. } | TypedStmtKind::Const { name, value, .. } =
            &stmt.kind
            && let Some(number) = self.number(ta, *value)?
        {
            self.known_numbers.insert(name.name.clone(), number);
            return Ok(Completion::Normal { super_called });
        }
        // Any other statement may assign a known local, or end the scope of one
        // that hides it. Only a block's and a `for` loop's own first statement
        // still runs right after the declarations.
        if !matches!(
            stmt.kind,
            TypedStmtKind::Block(_) | TypedStmtKind::For { .. }
        ) {
            self.known_numbers.clear();
        }
        let completion = self.walk_kind(ta, stmt, super_called)?;
        self.known_numbers.clear();
        Ok(completion)
    }

    fn walk_kind(
        &mut self,
        ta: &TypedAst,
        stmt: &TypedStmt,
        super_called: bool,
    ) -> Result<Completion, CompilerFailure> {
        let entry = Completion::Normal { super_called };
        Ok(match &stmt.kind {
            TypedStmtKind::Return(_) => {
                if !super_called {
                    self.early_returns.push(stmt.span);
                }
                Completion::Abrupt
            }
            TypedStmtKind::Throw { .. } | TypedStmtKind::Break | TypedStmtKind::Continue => {
                Completion::Abrupt
            }
            TypedStmtKind::Expr(expr) => {
                let is_call = matches!(
                    self::expr(ta, *expr)?.kind,
                    TypedExprKind::SuperCtorCall { .. }
                );
                self.has_super_call_statement |= is_call;
                Completion::Normal {
                    super_called: super_called || is_call,
                }
            }
            TypedStmtKind::Block(stmts) => self.walk_sequence(ta, stmts, super_called)?,
            TypedStmtKind::If {
                then_block,
                else_block,
                ..
            } => {
                let then = self.walk(ta, *then_block, super_called)?;
                let els = match else_block {
                    Some(block) => self.walk(ta, *block, super_called)?,
                    None => entry,
                };
                then.join(els)
            }
            TypedStmtKind::NarrowRegion { body, .. } => self.walk(ta, *body, super_called)?,
            TypedStmtKind::Try {
                body,
                catches,
                finally,
            } => {
                // A `catch` can start before the body's call, and `finally`
                // after any of them, so each is walked from the entry state.
                let mut state = self.walk(ta, *body, super_called)?;
                for c in catches {
                    state = state.join(self.walk(ta, c.body, super_called)?);
                }
                let Some(f) = finally else {
                    return Ok(state);
                };
                state.then(self.walk(ta, *f, super_called)?)
            }
            // A loop body may run zero times, or leave by `break` before its
            // call, so a call inside one never counts.
            TypedStmtKind::While { body, .. }
            | TypedStmtKind::DoWhile { body, .. }
            | TypedStmtKind::ForOf { body, .. } => {
                self.walk(ta, *body, super_called)?;
                entry
            }
            TypedStmtKind::For {
                init,
                condition,
                update,
                body,
            } => {
                let before_test = self.walk_sequence(ta, init, super_called)?;
                let first_test_passes = self.first_test_passes(ta, *condition)?;
                self.known_numbers.clear();
                let super_called = !before_test.can_finish_without_super();
                self.walk(ta, *body, super_called)?;
                let Some(update) = update else {
                    return Ok(before_test);
                };
                let updated = self.walk(ta, *update, super_called)?;
                // The update runs before the loop can end only if the first
                // test passes and no `break` leaves the loop. A `return` in
                // the body is reported on its own.
                if first_test_passes && !contains_break(ta, *body)? {
                    updated
                } else {
                    before_test
                }
            }
            // A `break` can leave a case before its call, and no case may
            // match, so only the entry state survives.
            TypedStmtKind::Switch { cases, default, .. } => {
                for body in cases.iter().map(|c| c.body).chain(*default) {
                    self.walk(ta, body, super_called)?;
                }
                entry
            }
            TypedStmtKind::ReboxLocal { .. }
            | TypedStmtKind::Let { .. }
            | TypedStmtKind::Const { .. }
            | TypedStmtKind::AssignLocal { .. }
            | TypedStmtKind::AssignGlobal { .. }
            | TypedStmtKind::AssignField { .. }
            | TypedStmtKind::SuperSet { .. }
            | TypedStmtKind::AssignIndex { .. } => entry,
        })
    }

    fn walk_sequence(
        &mut self,
        ta: &TypedAst,
        stmts: &[StmtId],
        super_called: bool,
    ) -> Result<Completion, CompilerFailure> {
        let mut state = Completion::Normal { super_called };
        for &stmt in stmts {
            match state {
                Completion::Normal { super_called } => {
                    state = self.walk(ta, stmt, super_called)?;
                }
                // Unreachable, but a call here still means the constructor has
                // one to check; walked as if it had run, so its `return`s
                // aren't reported.
                Completion::Abrupt => {
                    self.walk(ta, stmt, true)?;
                }
            }
        }
        Ok(state)
    }

    /// Whether a `for` loop's condition is known to hold when it is first
    /// tested, right after the loop's initializer.
    fn first_test_passes(
        &self,
        ta: &TypedAst,
        condition: Option<ExprId>,
    ) -> Result<bool, CompilerFailure> {
        let Some(condition) = condition else {
            return Ok(true);
        };
        let (op, lhs, rhs) = match &expr(ta, condition)?.kind {
            TypedExprKind::Boolean(value) => return Ok(*value),
            TypedExprKind::Binary { op, lhs, rhs } => (*op, *lhs, *rhs),
            _ => return Ok(false),
        };
        let (Some(lhs), Some(rhs)) = (self.number(ta, lhs)?, self.number(ta, rhs)?) else {
            return Ok(false);
        };
        Ok(match op {
            BinOp::Lt => lhs < rhs,
            BinOp::Le => lhs <= rhs,
            BinOp::Gt => lhs > rhs,
            BinOp::Ge => lhs >= rhs,
            _ => false,
        })
    }

    /// The number `id` is known to evaluate to.
    fn number(&self, ta: &TypedAst, id: ExprId) -> Result<Option<f64>, CompilerFailure> {
        Ok(match &expr(ta, id)?.kind {
            TypedExprKind::Number(number) => Some(*number),
            TypedExprKind::LocalRef { ident, .. } => self.known_numbers.get(&ident.name).copied(),
            _ => None,
        })
    }
}

/// Whether the loop body `id` has a `break` of that loop, reachable or not. The
/// completion analysis in `control_flow` trusts a `switch` to be exhaustive by
/// its subject's narrowed type, which a write through another name can make
/// stale: enough to require a `return`, not to prove that `super(...)` runs.
fn contains_break(ta: &TypedAst, id: StmtId) -> Result<bool, CompilerFailure> {
    let stmt = ta.try_stmt(id).map_err(crate::typechecker::arena_failure)?;
    let nested: Vec<StmtId> = match &stmt.kind {
        TypedStmtKind::Break => return Ok(true),
        TypedStmtKind::Block(stmts) => stmts.clone(),
        TypedStmtKind::If {
            then_block,
            else_block,
            ..
        } => std::iter::once(*then_block).chain(*else_block).collect(),
        TypedStmtKind::NarrowRegion { body, .. } => vec![*body],
        TypedStmtKind::Try {
            body,
            catches,
            finally,
        } => std::iter::once(*body)
            .chain(catches.iter().map(|clause| clause.body))
            .chain(*finally)
            .collect(),
        // A `break` in a nested loop or a `switch` leaves that construct.
        TypedStmtKind::While { .. }
        | TypedStmtKind::DoWhile { .. }
        | TypedStmtKind::For { .. }
        | TypedStmtKind::ForOf { .. }
        | TypedStmtKind::Switch { .. } => Vec::new(),
        TypedStmtKind::Return(_)
        | TypedStmtKind::Throw { .. }
        | TypedStmtKind::Continue
        | TypedStmtKind::Expr(_)
        | TypedStmtKind::ReboxLocal { .. }
        | TypedStmtKind::Let { .. }
        | TypedStmtKind::Const { .. }
        | TypedStmtKind::AssignLocal { .. }
        | TypedStmtKind::AssignGlobal { .. }
        | TypedStmtKind::AssignField { .. }
        | TypedStmtKind::SuperSet { .. }
        | TypedStmtKind::AssignIndex { .. } => Vec::new(),
    };
    for stmt in nested {
        if contains_break(ta, stmt)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn expr(ta: &TypedAst, id: ExprId) -> Result<&TypedExpr, CompilerFailure> {
    ta.try_expr(id).map_err(crate::typechecker::arena_failure)
}

#[cfg(test)]
mod tests {
    use super::super::test_util::{run_package, run_raw};

    const SKIPPED_IN_SOME_PATHS: &str = "
        class Base {
          v: number;
          constructor(x: number) { this.v = x; }
        }
        class Derived extends Base {
          constructor(c: boolean) { if (c) { super(1); } }
        }
    ";

    fn reports_skipped_super(messages: &[String]) -> bool {
        messages
            .iter()
            .any(|m| m.contains("can finish without calling `super(...)`"))
    }

    #[test]
    fn a_script_constructor_that_can_skip_super_is_rejected() {
        let source = format!("{SKIPPED_IN_SOME_PATHS}\nfunction main(): void {{}}\n");
        let messages: Vec<String> = run_raw(&source).into_iter().map(|d| d.message).collect();
        assert!(reports_skipped_super(&messages), "{messages:?}");
    }

    #[test]
    fn a_package_constructor_that_can_skip_super_is_rejected() {
        let source = format!(
            "{SKIPPED_IN_SOME_PATHS}\n/** Builds one. */\nexport function make(): number {{ return new Derived(true).v; }}\n"
        );
        let (_, _, diags) = run_package("@test/classes", &[("lib", &source)], &[]);
        let messages: Vec<String> = diags.into_iter().map(|d| d.message).collect();
        assert!(reports_skipped_super(&messages), "{messages:?}");
    }

    fn messages_for_body(body: &str) -> Vec<String> {
        let source = format!(
            "class Base {{ v: number = 1; }}
             interface Kind {{ k: \"a\" | \"b\" }}
             function flip(o: Kind): void {{ o.k = \"b\"; }}
             class Derived extends Base {{ constructor(c: boolean, k: number) {{ {body} }} }}
             function main(): void {{ new Derived(true, 0); }}"
        );
        run_raw(&source).into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn a_for_loops_head_counts_as_calling_super_where_it_must_run() {
        for body in [
            "for (super(); c; ) { }",
            "for (super(); c; k++) { if (c) return; }",
            "let i = 0; for (; i < 1; super()) { i++; }",
            "for (let i = 0, end = 1; i < end; super()) { i++; if (c) continue; }",
            "let i = 0; for (; i < 1; super()) { i++; for (;;) { break; } }",
            "let i = 0; for (; i <= 0; super()) { i++; switch (k) { case 1: break; } }",
            "let i = 0; for (; 1 > i; super()) { i++; if (c) throw new Error(\"x\"); }",
        ] {
            assert_eq!(messages_for_body(body), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn a_for_loops_update_that_may_not_run_is_no_super_call() {
        for body in [
            // The call makes the `switch` miss its only case.
            "let i = 0; const o: Kind = { k: \"a\" };
             for (; i < 1; super()) { i++; if (o.k === \"a\") {
                 flip(o); switch (o.k) { case \"a\": continue; } break; } }",
            "for (; c; super()) { }",
            "for (; false; super()) { }",
            "let i = 1; for (; i < 1; super()) { i++; }",
            "let i = k; for (; i < 1; super()) { i++; }",
            "let i = 0; i++; for (; i < 1; super()) { i++; }",
            "let i = 0; if (c) { i = 4; } for (; i < 1; super()) { i++; }",
            "let i = 5; { let i = 0; } for (; i < 1; super()) { i++; }",
            "let i = 0; for (; i < 1; super()) { if (c) break; i++; }",
            "let i = 0; for (; i < 1; super()) { i++; try { if (c) { break; } } finally { } }",
            "let i = 0; for (; i < 1; super()) { i++; try { k++; } finally { if (c) { break; } } }",
            "for (let i = 0; i < 1; i++) { super(); }",
        ] {
            let messages = messages_for_body(body);
            assert!(reports_skipped_super(&messages), "{body}: {messages:?}");
        }
    }
}
