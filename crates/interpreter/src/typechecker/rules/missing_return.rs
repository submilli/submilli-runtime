use super::body_walk::{self, Visitor};
use super::control_flow::{ControlFlow, control_flow};
use super::declarations::TypeDeclarations;
use crate::compiler_error::CompilerFailure;
use crate::typechecker::infer::with_fact;
use crate::typescript_messages as ts;
use crate::{
    ClosureBody, Diagnostic, ExprId, Severity, Span, StmtId, Type, TypedAst, TypedClassAccessor,
    TypedClassDecl, TypedStmtKind, TypedTypeDecl,
};

/// Named functions and class members are checked here; the closures nested
/// anywhere in the program are found by the shared walk.
pub(super) fn run(
    ta: &TypedAst,
    declarations: &TypeDeclarations<'_>,
    diags: &mut Vec<Diagnostic>,
) -> Result<(), CompilerFailure> {
    let mut rule = MissingReturn {
        ta,
        declarations,
        diags,
    };
    for f in &ta.functions {
        let subject = format!("function `{}`", f.name.name);
        rule.check(
            f.body,
            &f.return_type,
            f.name.span,
            &subject,
            Body::Function,
        )?;
    }
    for decl in &ta.types {
        if let TypedTypeDecl::Class(class) = decl {
            rule.check_class_members(class)?;
        }
    }
    body_walk::walk_program(ta, &mut rule)
}

struct MissingReturn<'a, 'd> {
    ta: &'a TypedAst,
    declarations: &'a TypeDeclarations<'d>,
    diags: &'a mut Vec<Diagnostic>,
}

/// What a checked body belongs to: a getter must return a value whatever its
/// type, while a function's rule depends on its return type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    Function,
    Getter,
}

impl MissingReturn<'_, '_> {
    /// Methods and getters; a constructor or setter returns no value, and an
    /// abstract member has no body.
    fn check_class_members(&mut self, class: &TypedClassDecl) -> Result<(), CompilerFailure> {
        let class_name = &class.name.name;
        for method in class
            .methods
            .iter()
            .filter(|method| !method.abstract_member)
        {
            let subject = format!("method `{class_name}.{}`", method.name.name);
            self.check(
                method.body,
                &method.return_type,
                method.name.span,
                &subject,
                Body::Function,
            )?;
        }
        for accessor in &class.accessors {
            let TypedClassAccessor::Getter {
                name,
                ret_ty,
                body,
                abstract_member: false,
                ..
            } = accessor
            else {
                continue;
            };
            let subject = format!("getter `{class_name}.{}`", name.name);
            self.check(*body, ret_ty, name.span, &subject, Body::Getter)?;
        }
        Ok(())
    }

    /// Reports `subject` — "function `f`", "method `C.m`" — when `body` can
    /// end without returning the value `return_type` requires.
    fn check(
        &mut self,
        body: StmtId,
        return_type: &Type,
        span: Span,
        subject: &str,
        body_kind: Body,
    ) -> Result<(), CompilerFailure> {
        let return_type = return_type.peel();
        if matches!(return_type, Type::Error) {
            return Ok(());
        }
        if control_flow(self.ta, self.declarations, body)? != ControlFlow::Falls {
            return Ok(());
        }
        // A getter must return something whatever its type, as TypeScript
        // requires (TS2378); `return undefined;` says so explicitly.
        if body_kind == Body::Getter && !contains_return(self.ta, body)? {
            self.diags.push(Diagnostic {
                severity: Severity::Error,
                span,
                message: ts::getter_must_return_a_value(),
                help: vec![
                    format!("{subject} has no `return`; a getter must return a value"),
                    "add a `return` with the value the getter reads".to_string(),
                ],
                notes: vec![],
            });
            return Ok(());
        }
        // `undefined` needs no value, and neither does a `void` return type,
        // alone or in a union.
        if matches!(return_type, Type::Undefined) || return_type.carries_void() {
            return Ok(());
        }
        // A type that admits `undefined` lets a body that returns somewhere fall
        // off the end, but one with no `return` of its own is a mistake, as
        // TypeScript reports (TS2355); a `return` in a nested closure does not count.
        let admits_undefined = permits_implicit_undefined(return_type);
        if admits_undefined && contains_return(self.ta, body)? {
            return Ok(());
        }
        let (fact, repairs) = if admits_undefined {
            (
                format!("{subject} returns `{return_type}` but has no `return`"),
                vec![
                    "add a `return` with a value, or a bare `return;`, which yields `undefined`"
                        .to_string(),
                ],
            )
        } else {
            (
                format!("{subject} does not return a value on all paths"),
                vec![],
            )
        };
        let message = if matches!(return_type, Type::Never) {
            ts::never_function_reaches_its_end()
        } else if contains_return(self.ta, body)? {
            ts::missing_ending_return()
        } else {
            ts::function_must_return_a_value()
        };
        self.diags.push(Diagnostic {
            severity: Severity::Error,
            span,
            message,
            help: with_fact(fact, repairs),
            notes: vec![],
        });
        Ok(())
    }
}

impl Visitor for MissingReturn<'_, '_> {
    fn visit_closure(
        &mut self,
        id: ExprId,
        return_type: &Type,
        body: &ClosureBody,
    ) -> Result<(), CompilerFailure> {
        let ClosureBody::Block(body) = body else {
            return Ok(());
        };
        if self.ta.placeholder_closures.contains(&id) {
            return Ok(());
        }
        let (span, subject) = match self.ta.nested_function_names.get(&id) {
            Some(name) => (name.span, format!("function `{}`", name.name)),
            None => (
                self.ta
                    .try_expr(id)
                    .map_err(crate::typechecker::arena_failure)?
                    .span,
                "arrow function".to_string(),
            ),
        };
        self.check(*body, return_type, span, &subject, Body::Function)
    }
}

/// Whether a body of return type `ty` may yield `undefined` by ending without
/// a value. `Error` counts so an already-reported type adds no second error.
fn permits_implicit_undefined(ty: &Type) -> bool {
    ty.any_member(&|member| {
        matches!(
            member,
            Type::Void | Type::Undefined | Type::Unknown | Type::Error
        )
    })
}

/// Whether `stmt_id` holds a `return` of its own body; one inside a nested
/// closure returns from the closure instead.
fn contains_return(ta: &TypedAst, stmt_id: StmtId) -> Result<bool, CompilerFailure> {
    let kind = &ta
        .try_stmt(stmt_id)
        .map_err(crate::typechecker::arena_failure)?
        .kind;
    let found = match kind {
        TypedStmtKind::Return(_) => true,
        TypedStmtKind::Block(stmts) => any_contains_return(ta, stmts.iter().copied())?,
        TypedStmtKind::If {
            then_block,
            else_block,
            ..
        } => any_contains_return(ta, std::iter::once(*then_block).chain(*else_block))?,
        TypedStmtKind::While { body, .. }
        | TypedStmtKind::DoWhile { body, .. }
        | TypedStmtKind::For { body, .. }
        | TypedStmtKind::ForOf { body, .. }
        | TypedStmtKind::NarrowRegion { body, .. } => contains_return(ta, *body)?,
        TypedStmtKind::Switch { cases, default, .. } => {
            any_contains_return(ta, cases.iter().map(|case| case.body).chain(*default))?
        }
        TypedStmtKind::Try {
            body,
            catches,
            finally,
        } => {
            let catches = catches.iter().map(|catch| catch.body);
            any_contains_return(ta, std::iter::once(*body).chain(catches).chain(*finally))?
        }
        TypedStmtKind::Let { .. }
        | TypedStmtKind::Const { .. }
        | TypedStmtKind::Expr(_)
        | TypedStmtKind::Throw { .. }
        | TypedStmtKind::Break
        | TypedStmtKind::Continue
        | TypedStmtKind::ReboxLocal { .. }
        | TypedStmtKind::AssignLocal { .. }
        | TypedStmtKind::AssignGlobal { .. }
        | TypedStmtKind::AssignField { .. }
        | TypedStmtKind::SuperSet { .. }
        | TypedStmtKind::AssignIndex { .. } => false,
    };
    Ok(found)
}

fn any_contains_return(
    ta: &TypedAst,
    stmts: impl IntoIterator<Item = StmtId>,
) -> Result<bool, CompilerFailure> {
    for stmt in stmts {
        if contains_return(ta, stmt)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::super::test_util::{infer_script_with, run, run_lines, run_package};

    #[test]
    fn void_no_return() {
        let diags = run("function f(): void { }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn void_with_return() {
        let diags = run("function f(): void { return; }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn non_void_returns_all_paths() {
        let diags = run("function f(): number { return 1; }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn non_void_missing_return() {
        let diags = run("function f(): number { }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "A function whose declared type is neither 'undefined', 'void', nor 'any' must return a value."
        );
    }

    #[test]
    fn if_else_both_return() {
        let diags =
            run("function f(b: boolean): number { if (b) { return 1; } else { return 2; } }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn if_else_only_then_returns() {
        let diags = run("function f(b: boolean): number { if (b) { return 1; } else { } }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Function lacks ending return statement and return type does not include 'undefined'."
        );
    }

    #[test]
    fn if_else_only_else_returns() {
        let diags = run("function f(b: boolean): number { if (b) { } else { return 2; } }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Function lacks ending return statement and return type does not include 'undefined'."
        );
    }

    #[test]
    fn if_no_else_with_return() {
        let diags = run("function f(b: boolean): number { if (b) { return 1; } }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Function lacks ending return statement and return type does not include 'undefined'."
        );
    }

    /// A `while (true)` that never breaks can only leave by its `return`, as tsc
    /// also concludes.
    #[test]
    fn while_true_with_return_inside_returns_on_all_paths() {
        let diags = run("function f(): number { while (true) { return 1; } }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn while_true_that_breaks_diagnoses() {
        let diags =
            run("function f(b: boolean): number { while (true) { if (b) { break; } return 1; } }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Function lacks ending return statement and return type does not include 'undefined'."
        );
    }

    #[test]
    fn while_with_a_condition_diagnoses() {
        let diags = run("function f(b: boolean): number { while (b) { return 1; } }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Function lacks ending return statement and return type does not include 'undefined'."
        );
    }

    #[test]
    fn nested_block_with_return() {
        let diags = run("function f(): number { { return 1; } }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn error_return_type_no_cascade() {
        let diags = run("function f(): foo { }");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'foo'.");
    }

    #[test]
    fn multiple_functions_independent() {
        let diags = run("function ok(): number { return 1; } function bad(): number { }");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "A function whose declared type is neither 'undefined', 'void', nor 'any' must return a value."
        );
    }

    #[test]
    fn arrow_block_body_missing_return_diagnoses() {
        let diags = run("function host(): void { let f = (x: number): number => { let y = x; }; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("A function whose declared type is neither 'undefined', 'void', nor 'any' must return a value.")),
            "expected arrow missing-return diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn arrow_block_body_with_return_ok() {
        let diags = run("function host(): void { let f = (x: number): number => { return x; }; }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn arrow_expression_body_skipped() {
        let diags = run("function host(): void { let f = (x: number): number => x * 2; }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn arrow_void_block_body_skipped() {
        let diags =
            run("function host(): void { let f = (x: number) => { console.log(x.toString()); }; }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    const LEVELS: &str = "/** Levels. */\nexport enum Level { Low, High }\n";

    const SWITCH_OVER_LEVEL: &str = "function name(level: Level): string {\n\
           switch (level) {\n\
             case Level.Low: return \"low\";\n\
             case Level.High: return \"high\";\n\
           }\n\
         }\n";

    fn package_messages(
        modules: &[(&str, &str)],
        dependencies: &[crate::PackageDeclaration],
    ) -> Vec<String> {
        let (_, _, diags) = run_package("@test/package", modules, dependencies);
        diags.into_iter().map(|diag| diag.message).collect()
    }

    #[test]
    fn a_package_function_missing_a_return_diagnoses() {
        let messages = package_messages(
            &[(
                "lib",
                "function f(b: boolean): number { if (b) { return 1; } }\n",
            )],
            &[],
        );
        assert_eq!(
            messages,
            [
                "Function lacks ending return statement and return type does not include 'undefined'."
            ]
        );
    }

    #[test]
    fn a_switch_over_an_enum_of_another_module_is_exhaustive() {
        let lib = format!("import {{ Level }} from \"./levels\";\n{SWITCH_OVER_LEVEL}");
        let messages = package_messages(
            &[
                ("lib", &lib),
                ("levels", LEVELS),
                // Same name, more variants: must not be the one looked up.
                ("other", "export enum Level { Low, High, Extreme }\n"),
            ],
            &[],
        );
        assert!(messages.is_empty(), "{messages:?}");
    }

    #[test]
    fn a_switch_missing_a_variant_of_another_modules_enum_diagnoses() {
        let messages = package_messages(
            &[
                (
                    "lib",
                    "import { Level } from \"./levels\";\n\
                     function name(level: Level): string {\n\
                       switch (level) {\n\
                         case Level.Low: return \"low\";\n\
                       }\n\
                     }\n",
                ),
                ("levels", LEVELS),
            ],
            &[],
        );
        assert_eq!(
            messages,
            [
                "Function lacks ending return statement and return type does not include 'undefined'."
            ]
        );
    }

    #[test]
    fn a_switch_over_an_enum_of_a_dependency_is_exhaustive() {
        let (_, dependency, diags) = run_package("@test/levels", &[("lib", LEVELS)], &[]);
        assert!(diags.is_empty(), "{diags:?}");
        let lib = format!("import {{ Level }} from \"@test/levels\";\n{SWITCH_OVER_LEVEL}");
        let messages = package_messages(&[("lib", &lib)], std::slice::from_ref(&dependency));
        assert!(messages.is_empty(), "{messages:?}");
    }

    #[test]
    fn a_script_switch_over_an_imported_enum_is_exhaustive() {
        let (_, dependency, diags) = run_package("@test/levels", &[("lib", LEVELS)], &[]);
        assert!(diags.is_empty(), "{diags:?}");
        let source = format!(
            "import {{ Level }} from \"@test/levels\";\n{SWITCH_OVER_LEVEL}function main(): void {{ }}\n"
        );
        let (ta, diags) = infer_script_with(&source, std::slice::from_ref(&dependency));
        assert!(diags.is_empty(), "{diags:?}");
        let resolved = crate::typechecker::rules::check_script(&ta, &[&dependency]).unwrap();
        assert!(resolved.is_empty(), "{resolved:?}");
        // Inference saw the enum's members, so the check needs no declaration.
        let unresolved = crate::check(&ta).unwrap();
        assert!(unresolved.is_empty(), "{unresolved:?}");
    }

    #[test]
    fn class_members_and_their_closures_are_checked() {
        let source = "function main(): void { }
class C {
  n: number = 0;
  readonly f: () => number = () => {
    if (this.n > 0) {
      return 1;
    }
  };
  pick(flag: boolean): number {
    const inner = (): number => {
      if (flag) {
        return 1;
      }
    };
    if (flag) {
      return inner();
    }
  }
  get sign(): number {
    if (this.n > 0) {
      return 1;
    }
  }
  set value(v: number) {
    this.n = v;
  }
}
";
        let reported = |message: &str, line| (message.to_string(), line);
        assert_eq!(
            run_lines(source),
            [
                // The field's arrow is contextually typed, so its fall-off end
                // adds `undefined` to the inferred return, as in TypeScript.
                reported(
                    "Type '() => number | undefined' is not assignable to type '() => number'.",
                    4
                ),
                reported(
                    "Function lacks ending return statement and return type does not include 'undefined'.",
                    9
                ),
                reported(
                    "Function lacks ending return statement and return type does not include 'undefined'.",
                    19
                ),
                reported(
                    "Function lacks ending return statement and return type does not include 'undefined'.",
                    10
                ),
            ]
        );
    }

    #[test]
    fn an_unknown_body_that_returns_somewhere_may_fall_off_the_end() {
        let diags = run(
            "function f(flag: boolean): unknown { if (flag) { return 1; } }\n\
             class C { m(flag: boolean): unknown { if (flag) { return 1; } } }\n\
             const g = (flag: boolean): unknown => { if (flag) { return 1; } };\n",
        );
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn an_unknown_body_that_never_returns_is_rejected() {
        let messages: Vec<String> = run(
            "function f(): unknown { const g = (): number => { return 1; }; g(); }\n\
             class C { get v(): unknown { console.log(\"x\"); } }\n",
        )
        .into_iter()
        .map(|diag| diag.message)
        .collect();
        assert_eq!(
            messages,
            [
                "A function whose declared type is neither 'undefined', 'void', nor 'any' must return a value.",
                "A 'get' accessor must return a value.",
            ]
        );
    }
}
