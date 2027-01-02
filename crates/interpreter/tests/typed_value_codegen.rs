//! Alternate front ends supply these valid TypeScript forms directly. The engine
//! front end rejects several of them, so marker calls let it build the surrounding
//! tree; each test then replaces only that marker with the reported TypedAst.
use submilli_engine::{
    BinOp, FileId, Ident, RuntimeConfig, Type, TypedArrayElement, TypedAst, TypedExpr,
    TypedExprKind, TypedObjectMember, TypedStmtKind, UnOp,
};

fn run(source: &str, prepare: impl FnOnce(&mut TypedAst) + Send + 'static) -> String {
    try_run(source, RuntimeConfig::default(), prepare)
        .expect("valid typed program loads and runs")
        .expect("main returns a value")
}

/// [`run`] under `config`, giving `main`'s value or the error that ended it.
fn try_run(
    source: &str,
    config: RuntimeConfig,
    prepare: impl FnOnce(&mut TypedAst) + Send + 'static,
) -> wasmtime::Result<Option<String>> {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (mut ast, diagnostics) =
                submilli_engine::compile::typecheck_to_typed_ast(&source, FileId(0));
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            prepare(&mut ast);
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let dependencies = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .collect::<Vec<_>>();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                &source,
                "typed-values.ts",
                FileId(0),
                &ast,
                &dependencies,
            )
            .unwrap();
            let compiled = submilli_engine::CompiledScript {
                wasm: generated.wasm,
                type_info: generated.type_info,
                warnings: vec![],
                timings: Default::default(),
            };
            pollster::block_on(config.run_compiled(&compiled)).map(|outcome| outcome.value)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn constructs_through_a_union_of_constructors() {
    // Replace the source constructs with markers so the engine front end can
    // build the surrounding tree. Use an empty array for the spread whose
    // empty tuple type the engine parser cannot spell. In makeBytes the
    // dynamic receiver stays unknown, as with TypeScript's erased cast.
    let source = include_str!("typed_value_sources/construct-union.ts")
        .replace("new c()", "constructMarker(c)")
        .replace("new c(\"x\")", "patternMarker(c, \"x\")")
        .replace("new c(...empty())", "spreadMarker(c, empty())")
        .replace("empty(): []", "empty(): number[]")
        .replace(
            "new (c as typeof Uint8Array)(size())",
            "bytesMarker(c, size())",
        );
    let source = format!(
        "function constructMarker(c: typeof TextEncoder | typeof TextDecoder): unknown {{ return c; }}
         function patternMarker(c: typeof RegExp | typeof TextEncoder, pattern: string): unknown {{ return c; }}
         function spreadMarker(c: typeof TextEncoder | typeof TextDecoder, empty: number[]): unknown {{ return c; }}
         function bytesMarker(c: unknown, size: number): Uint8Array {{ return new Uint8Array(size); }}
         {source}"
    );
    let (sources, _) = submilli_engine::Sources::single("construct-union.ts", &source).unwrap();
    assert_eq!(
        run(&source, move |ast| {
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
                    continue;
                };
                let (constructor_args, authored) = match mangled.as_str() {
                    "main#constructMarker" => (vec![], vec![]),
                    "main#patternMarker" | "main#bytesMarker" => {
                        (vec![args[1]], vec![TypedArrayElement::Value(args[1])])
                    }
                    "main#spreadMarker" => (vec![], vec![TypedArrayElement::Spread(args[1])]),
                    _ => continue,
                };
                let span = expr.span;
                expr.kind = TypedExprKind::MethodCall {
                    receiver: args[0],
                    iface: submilli_engine::mangle::prelude("Object"),
                    member: submilli_engine::Member::ConstructSignature(span),
                    args: constructor_args,
                    type_predicate: None,
                    private_name: None,
                };
                ast.record_authored_arguments(span, authored);
                count += 1;
            }
            assert_eq!(count, 4);
            assert_dynamic_constructor_edges(ast, &sources);
        }),
        "3"
    );
}

/// `const log = c.log` of a `Console` reads the method as a value: `console`
/// is an object holding its `log`, as is any other object typed `Console`, so
/// a front end reads it as it reads any interface method by name. The read
/// closure keeps `log`'s rest parameter through a fixed-arity type.
#[test]
fn reads_console_log_as_a_value() {
    let source = r#"
        let seen = 0;
        function readLog(_c: Console): (...xs: unknown[]) => void {
            return (..._xs: unknown[]): void => {};
        }
        function main(): string {
            const log = readLog(console);
            log("read", 1);
            const two: (a: unknown, b: unknown) => void = readLog(console);
            two("fixed", "arity");
            const mine: Console = {
                log(...xs: unknown[]): void {
                    seen = xs.length;
                },
            };
            const own = readLog(mine);
            own(1, 2, 3);
            return String(typeof log) + "|" + String(seen) + "|" + String(log === readLog(console));
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            let mut reads = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                if mangled.as_str() != "main#readLog" {
                    continue;
                }
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::FieldAccess {
                    receiver: args[0],
                    name: Ident {
                        name: "log".into(),
                        span: expr.span,
                    },
                    private_name: None,
                };
                reads += 1;
            }
            assert_eq!(reads, 4);
        }),
        "function|3|true"
    );
}

#[test]
fn dynamically_constructs_a_namespaced_constructor() {
    let source = r#"
        function main(): number {
            const c = Temporal.Duration;
            if (String(c) !== "function Duration() { [native code] }") return -1;
            return (new c(0, 0, 0, 0, 3)).hours;
        }
    "#;
    assert_eq!(run(source, |_| {}), "3");
    assert_eq!(
        run(source, |ast| {
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                if let TypedExprKind::MethodCall {
                    iface,
                    member: submilli_engine::Member::ConstructSignature(_),
                    ..
                } = &mut ast.try_expr_mut(id).unwrap().kind
                {
                    *iface = submilli_engine::mangle::prelude("Object");
                    count += 1;
                }
            }
            assert_eq!(count, 1);
        }),
        "3"
    );
}

fn assert_dynamic_constructor_edges(ast: &TypedAst, sources: &submilli_engine::Sources) {
    let (prelude, host, internal) =
        submilli_engine::runtime::prelude::cached_runtime_package_declarations();
    let declaration = submilli_engine::PackageDeclaration::with_package("main");
    let authority = submilli_engine::authority::analyse(
        &declaration,
        ast,
        sources,
        prelude.iter().chain(host).chain(internal),
    )
    .unwrap();
    for caller in ["main#make", "main#makeBytes"] {
        assert!(authority.edges.iter().any(|edge| {
            edge.caller == caller
                && edge.unresolved
                && edge.target.is_none()
                && edge.reason.as_deref() == Some("dynamic constructor target")
        }));
    }
}

#[test]
fn array_method_write_reports_a_typecheck_error() {
    let source = include_str!("typed_value_sources/array-method-write.ts")
        .replace("values.push = replacement", "write(values, replacement)");
    let source =
        format!("function write(a: number[], f: (n: number) => number): void {{}}\n{source}");
    submilli_engine::compiler_thread::run(|| {
        let (mut ast, diagnostics) =
            submilli_engine::compile::typecheck_to_typed_ast(&source, FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(replace_field_write_markers(&mut ast, "push"), 1);
        let diagnostics = submilli_engine::typechecker::rules::check_script_submilli(&ast, &[])
            .expect("check array method write");
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == submilli_engine::Severity::Error
                    && diagnostic
                        .message
                        .contains("cannot assign to named property `push` on an array")
            }),
            "{diagnostics:?}"
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn tuple_length_write_uses_array_setter() {
    let source = include_str!("typed_value_sources/tuple-length-write.ts")
        .replace("named.length = 1", "write(named, 1)")
        .replace("tuple[\"length\"] = size", "write(tuple, size)");
    let source = format!("function write(a: [number, number?], n: number): void {{}}\n{source}");
    assert_eq!(
        run(&source, |ast| {
            assert_eq!(replace_field_write_markers(ast, "length"), 2);
        }),
        "0"
    );
}

fn replace_field_write_markers(ast: &mut TypedAst, name: &str) -> usize {
    let marker = submilli_engine::mangle::package_symbol("main", "write");
    let mut replaced = 0;
    for id in ast.stmt_ids().unwrap() {
        let stmt = ast.try_stmt(id).unwrap();
        let TypedStmtKind::Expr(expr) = stmt.kind else {
            continue;
        };
        let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(expr).unwrap().kind else {
            continue;
        };
        if mangled != &marker {
            continue;
        }
        ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignField {
            receiver: args[0],
            value: args[1],
            name: Ident {
                name: name.into(),
                span: stmt.span,
            },
            private_name: None,
        };
        replaced += 1;
    }
    replaced
}

#[test]
fn concatenation_can_have_a_template_literal_type() {
    let source =
        include_str!("typed_value_sources/template-concatenation.ts").replace(": `k${number}`", "");
    assert_eq!(
        run(&source, |ast| {
            let mut replaced = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if matches!(expr.kind, TypedExprKind::Binary { op: BinOp::Add, .. }) {
                    expr.ty = Type::TemplateLiteral {
                        parts: vec!["k".into(), "".into()],
                        substitutions: vec![Type::Number],
                    };
                    replaced += 1;
                }
            }
            assert_eq!(replaced, 1);
        }),
        "k3"
    );
}

/// The engine front end rejects `+` of a string and an object, so the source's
/// `addend` becomes a function to `string`, and the tree then adds its argument.
#[test]
fn adding_a_value_to_a_string_converts_it_as_javascript_does() {
    let source = include_str!("typed_value_sources/string-plus-value.ts").replace(
        "function addend<T>(value: T): T { return value; }",
        "function addend(value: unknown): string { return \"\"; }",
    );
    let expected = [
        "a1[object Object]",
        "h1",
        "i1,2",
        "b1",
        "1b",
        "c[object Object]",
        "d1,2",
        "d1,2,3",
        "dp,4",
        "d1,2,3",
        "d2,3",
        "e3",
        "true",
        "eundefined",
        "enull",
        "5e",
        "m1.5",
        "m2.5",
        "mnamed",
        "m[object Object]",
        "m7",
        "m[object Map]",
        "m[object Set]",
        "m1,2",
        "m/a/g",
        "mError: bad",
        "t1",
        "t1,2",
        "t2",
        "ts",
        "ttrue",
        "1t",
        "1,2t",
        "2t",
        "undefinedt",
        "es",
        "e1",
        "e1,2",
        "enull",
        "eundefined",
        "otext",
        "onull",
        "o[object Object]",
        "TypeError",
        "TypeError",
        "TypeError",
        "TypeError",
        "TypeError",
        "RangeError: own",
        "oPT1H",
        "x1",
        "1x",
        "c11,2!3",
        "vundefined",
        "123456v",
    ];
    let operands = source.matches("addend(").count() - 1;
    let value = run(&source, move |ast| {
        assert_eq!(replace_calls_by_argument(ast, "main#addend"), operands);
    });
    assert_eq!(value, expected.join("|"));
}

/// Puts the argument of each call of `marker` in the call's place, and returns
/// how many there were.
fn replace_calls_by_argument(ast: &mut TypedAst, marker: &str) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        if let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(id).unwrap().kind
            && mangled.as_str() == marker
        {
            *ast.try_expr_mut(id).unwrap() = ast.try_expr(args[0]).unwrap().clone();
            replaced += 1;
        }
    }
    replaced
}

/// The engine front end compares only two numbers, two strings or two bigints,
/// so the source's `operand` becomes a function to `number`, and the tree then
/// compares its argument.
#[test]
fn comparing_values_converts_them_as_javascript_does() {
    let source = include_str!("typed_value_sources/compare-values.ts").replace(
        "function operand<T>(value: T): T { return value; }",
        "function operand(value: unknown): number { return 0; }",
    );
    // Each group of digits answers `<`, `>`, `<=` and `>=`, unless the source
    // passes other comparisons to `bits`.
    let expected = [
        "1100",
        "0011",
        "1010",
        "0101",
        "0101",
        "0000",
        "0000",
        "1010",
        "1010",
        "0101",
        "1010",
        "0101",
        "11",
        "1010",
        "0101",
        "0000",
        "0011",
        "1010",
        "0101",
        "0011",
        "0101",
        "1101",
        "111",
        "1010",
        "1010",
        "0011",
        "0101",
        "1010",
        "1010",
        "1010",
        "0000",
        "1010",
        "1010",
        "0101",
        "1010",
        "1010",
        "0000",
        "1010",
        "1010",
        "1010",
        "1010",
        "1010",
        "1010",
        "1010",
        "1010",
        "0000",
        "0011",
        "0000",
        "0101",
        "0101",
        "0011",
        "0000",
        "0011",
        "1010",
        "1010",
        "TypeError",
        "TypeError",
        "RangeError: own",
        "TypeError",
        "yes",
        "no",
        "abABcdCD",
        "greater",
    ];
    let operands = source.matches("operand(").count() - 1;
    let value = run(&source, move |ast| {
        assert_eq!(replace_calls_by_argument(ast, "main#operand"), operands);
    });
    assert_eq!(value, expected.join("|"));
}

/// The engine front end rejects arithmetic on a type parameter, so the source's
/// `num` and `big` become functions to `number` and `bigint`, and the tree then
/// computes their arguments. The answers are Node's for the source as written.
#[test]
fn arithmetic_on_a_type_parameter_computes_as_javascript_does() {
    let source =
        generic_arithmetic_operands(include_str!("typed_value_sources/generic-arithmetic.ts"));
    let operands = source.matches("num(").count() + source.matches("big(").count() - 2;
    let value = run(&source, move |ast| {
        assert_eq!(replace_arithmetic_operands(ast), operands);
    });
    assert_eq!(
        value,
        [
            "9,5,14,3.5,1,49",
            "-5,-9,-14,-3.5,-1,49",
            "0.30000000000000004,-0.1,0.020000000000000004,0.5,0.1,0.6309573444801932",
            "0,0,0,NaN,NaN,1",
            "NaN,NaN,NaN,NaN,NaN,NaN",
            "Infinity,-Infinity,Infinity,0,1,NaN",
            "9,5,14,3.5,1,49",
            "9,5,14,3.5,1,49",
            "9,5,14,3,1,49",
            "-5,-9,-14,-3,-1,49",
            "8",
            "3",
            "6 4 2.50 12",
        ]
        .join("|")
    );
}

/// TypeScript types `a - b` as `number` for operands that may hold bigints. The
/// value stays the bigint JavaScript gives, as for `-a`, until something needs a
/// number. Each operation runs in its own module, so a missing import isn't
/// hidden by another's.
#[test]
fn arithmetic_on_bigints_typed_as_numbers_gives_bigints() {
    for (operator, expected) in [
        ("+", "7"),
        ("-", "3"),
        ("*", "10"),
        ("/", "2"),
        ("%", "1"),
        ("**", "25"),
        ("&", "0"),
        ("|", "7"),
        ("^", "7"),
        ("<<", "20"),
        (">>", "1"),
    ] {
        for (bound, call, expected) in [
            (
                "bigint",
                "compute<bigint>(5n, 2n)",
                format!("bigint {expected}"),
            ),
            (
                "number | bigint",
                "compute<bigint>(5n, 2n)",
                format!("bigint {expected}"),
            ),
            (
                "number | bigint",
                "compute<number>(5, 2)",
                format!("number {}", if operator == "/" { "2.5" } else { expected }),
            ),
        ] {
            let source = generic_arithmetic_operands(&format!(
                "function num<T>(value: T): T {{ return value; }}
                function compute<T extends {bound}>(a: T, b: T): string {{
                    const result = num(a) {operator} num(b);
                    return `${{typeof result}} ${{result}}`;
                }}
                function main(): string {{ return {call}; }}"
            ));
            let value = run(&source, |ast| {
                assert_eq!(replace_arithmetic_operands(ast), 2);
            });
            assert_eq!(value, expected, "{operator} on {bound}: {call}");
        }
    }
}

/// Such a result throws where only a number will do: a receiver, and required
/// and optional parameters of host functions and of the program's own. An index is
/// a property name, so it takes a bigint.
#[test]
fn a_bigint_typed_as_a_number_throws_where_a_number_is_needed() {
    for (use_, number, bigint) in [
        ("(num(a) - num(b)).toFixed(1)", "3.0", "TypeError"),
        ("\"abcdef\".charAt(num(a) - num(b))", "d", "TypeError"),
        ("\"abcdef\".slice(num(a) - num(b))", "def", "TypeError"),
        (
            "[1, 2, 3, 4].slice(num(a) - num(b)).join()",
            "4",
            "TypeError",
        ),
        ("(1.5).toFixed(num(a) - num(b))", "1.500", "TypeError"),
        ("[1, 2, 3, 4][num(a) - num(b)]", "4", "4"),
        ("half(num(a) - num(b))", "1.5", "TypeError"),
        ("half(1, num(a) & num(b))", "0.5", "TypeError"),
        ("half(1, num(a) - num(b))", "3.5", "TypeError"),
    ] {
        for (call, expected) in [
            ("compute<number>(5, 2)", number),
            ("compute<bigint>(5n, 2n)", bigint),
        ] {
            let source = generic_arithmetic_operands(&format!(
                "function num<T>(value: T): T {{ return value; }}
                function half(n: number, extra?: number): number {{ return n / 2 + (extra ?? 0); }}
                function compute<T extends number | bigint>(a: T, b: T): string {{
                    try {{ return String({use_}); }}
                    catch (error) {{ return error instanceof TypeError ? \"TypeError\" : \"other\"; }}
                }}
                function main(): string {{ return {call}; }}"
            ));
            let value = run(&source, |ast| {
                assert_eq!(replace_arithmetic_operands(ast), 2);
            });
            assert_eq!(value, expected, "{use_} in {call}");
        }
    }
}

/// An exponent too large for the result cap is refused before any work, as in
/// `**` of two operands typed `bigint`.
#[test]
fn a_bigint_power_on_a_type_parameter_is_capped() {
    let source = generic_arithmetic_operands(
        "function big<T>(value: T): T { return value; }
        function power<T extends bigint>(a: T, b: T): bigint { return big(a) ** big(b); }
        function main(): string {
            try { power<bigint>(10n, 4000000000n); return \"computed\"; }
            catch (error) { return error instanceof RangeError ? \"RangeError\" : \"other\"; }
        }",
    );
    let value = run(&source, |ast| {
        assert_eq!(replace_arithmetic_operands(ast), 2);
    });
    assert_eq!(value, "RangeError");
}

/// Without a charge for the operands, the loop finishes within the lower fuel.
#[test]
fn bigint_arithmetic_on_a_type_parameter_pays_for_its_operands() {
    for operator in ["+", "-", "*", "/", "%"] {
        let run = |fuel| {
            let source = generic_arithmetic_operands(&format!(
                "function big<T>(value: T): T {{ return value; }}
                function compute<T extends bigint>(a: T, b: T): void {{ big(a) {operator} big(b); }}
                function main(): string {{
                    const a = 7n ** 20000n;
                    const b = 7n ** 10000n;
                    for (let i = 0; i < 400; i++) {{ compute<bigint>(a, b); }}
                    return \"computed\";
                }}"
            ));
            let config = RuntimeConfig {
                fuel,
                ..RuntimeConfig::default()
            };
            try_run(&source, config, |ast| {
                assert_eq!(replace_arithmetic_operands(ast), 2);
            })
        };
        let error = run(3_000_000).unwrap_err();
        assert_eq!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::OutOfFuel),
            "{operator}: {error:?}"
        );
        assert_eq!(
            run(RuntimeConfig::default().fuel).unwrap().as_deref(),
            Some("computed"),
            "{operator}"
        );
    }
}

fn generic_arithmetic_operands(source: &str) -> String {
    source
        .replace(
            "function num<T>(value: T): T { return value; }",
            "function num(value: unknown): number { return 0; }",
        )
        .replace(
            "function big<T>(value: T): T { return value; }",
            "function big(value: unknown): bigint { return 0n; }",
        )
}

fn replace_arithmetic_operands(ast: &mut TypedAst) -> usize {
    replace_calls_by_argument(ast, "main#num") + replace_calls_by_argument(ast, "main#big")
}

/// An operand typed by a reference to an alias of a primitive. Each pair runs in
/// its own module, so a missing import isn't hidden by another pair's.
#[test]
fn comparing_alias_references_reads_the_aliased_type() {
    let alias_reference = |name: &str| Type::AliasRef {
        package: submilli_engine::Package("main".into()),
        name: name.into(),
        mangled: submilli_engine::mangle::package_symbol("main", name),
        args: Vec::new(),
    };
    for (left, right, expected) in [
        (("Count", "1"), ("Count", "2"), "true"),
        (("Text", "\"10\""), ("Text", "\"9\""), "true"),
        (("Big", "1n"), ("Big", "2n"), "true"),
        (("Count", "1"), ("Big", "2n"), "true"),
        (("Big", "2n"), ("Count", "1"), "false"),
        (("Flag", "false"), ("Flag", "true"), "true"),
        (("Either", "10"), ("Text", "\"9\""), "false"),
    ] {
        let source = format!(
            "type Count = number; type Text = string; type Big = bigint; type Flag = boolean;
            type Either = number | string;
            function left(value: unknown): number {{ return 0; }}
            function right(value: unknown): number {{ return 0; }}
            function less(a: unknown, b: unknown): boolean {{ return left(a) < right(b); }}
            function main(): string {{ return String(less({}, {})); }}",
            left.1, right.1
        );
        let types = [
            ("main#left", alias_reference(left.0)),
            ("main#right", alias_reference(right.0)),
        ];
        let value = run(&source, move |ast| {
            for id in ast.expr_ids().unwrap() {
                let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(id).unwrap().kind
                else {
                    continue;
                };
                let Some((_, ty)) = types.iter().find(|(name, _)| mangled.as_str() == *name) else {
                    continue;
                };
                let mut operand = ast.try_expr(args[0]).unwrap().clone();
                operand.ty = ty.clone();
                *ast.try_expr_mut(id).unwrap() = operand;
            }
        });
        assert_eq!(value, expected, "{left:?} < {right:?}");
    }
}

#[test]
fn logical_and_preserves_falsy_generic_intersections() {
    assert_eq!(
        run(
            include_str!("typed_value_sources/generic-logical-and.ts"),
            |ast| {
                let mut replaced = 0;
                for id in ast.expr_ids().unwrap() {
                    let TypedExprKind::Binary {
                        op: BinOp::And,
                        lhs,
                        rhs,
                    } = ast.try_expr(id).unwrap().kind
                    else {
                        continue;
                    };
                    let parameter = Type::TypeVar("T".into());
                    let (left, right) = if ast.try_expr(rhs).unwrap().ty == Type::String {
                        (
                            Type::union(vec![
                                Type::Intersection(vec![
                                    parameter.clone(),
                                    Type::BooleanLiteral(false),
                                ]),
                                Type::Intersection(vec![parameter, Type::BooleanLiteral(true)]),
                            ]),
                            Type::String,
                        )
                    } else {
                        (
                            Type::Intersection(vec![parameter, Type::Number]),
                            Type::Boolean,
                        )
                    };
                    ast.try_expr_mut(lhs).unwrap().ty = left;
                    ast.try_expr_mut(id).unwrap().ty = right;
                    replaced += 1;
                }
                assert_eq!(replaced, 2);
            }
        ),
        "0"
    );
}

#[test]
fn placeholders_do_not_replace_captured_parameter_bindings() {
    assert_eq!(
        run(
            include_str!("typed_value_sources/nested-captured-parameter.ts"),
            |ast| {
                // An alternate front end can append placeholders after the real closures.
                let mut replacements = std::collections::BTreeMap::new();
                for id in std::mem::take(&mut ast.placeholder_closures) {
                    let placeholder = ast.try_expr(id).unwrap().clone();
                    let new_id = ast.try_push_expr(placeholder).unwrap();
                    ast.placeholder_closures.extend([id, new_id]);
                    replacements.insert(id, new_id);
                }
                assert_eq!(replacements.len(), 3);
                for id in ast.stmt_ids().unwrap() {
                    if let TypedStmtKind::Let { value, .. } =
                        &mut ast.try_stmt_mut(id).unwrap().kind
                        && let Some(replacement) = replacements.get(value)
                    {
                        *value = *replacement;
                    }
                }
            }
        ),
        "0"
    );
}

#[test]
fn generic_spread_copies_own_fields() {
    let source = include_str!("typed_value_sources/spread.ts").replace("{ ...t }", "copy(t)");
    let source = format!("function copy<T>(t: T): T {{ return t; }}\n{source}");
    assert_eq!(
        run(&source, |ast| {
            ast.shapes
                .push(submilli_engine::Shape::from_type(&Type::empty_object()).unwrap());
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::GenericCall { mangled, args, .. } = &expr.kind else {
                    continue;
                };
                if mangled != &submilli_engine::mangle::package_symbol("main", "copy") {
                    continue;
                }
                let object = ast
                    .try_push_expr(TypedExpr {
                        span: expr.span,
                        ty: Type::empty_object(),
                        kind: TypedExprKind::ObjectLiteral {
                            fields: vec![],
                            members: vec![TypedObjectMember::Spread {
                                source: args[0].expr,
                                by_name: false,
                            }],
                        },
                    })
                    .unwrap();
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::Cast {
                    value: object,
                    target_ty: expr.ty,
                    check: None,
                };
                count += 1;
            }
            assert_eq!(count, 4);
        }),
        "0"
    );
}

#[test]
fn function_spread_has_no_enumerable_fields() {
    // A placeholder structural view lets the engine infer the ordinary object
    // spread layout. Remove that view to supply the function-typed source.
    let source = include_str!("typed_value_sources/function-spread.ts")
        .replace("...f,", "...(f as object),")
        .replace("...five", "...(five as object)")
        .replace("...getFunction()", "...(getFunction() as object)");
    assert_eq!(
        run(&source, |ast| {
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                if let TypedExprKind::Cast { value, .. } = expr.kind
                    && matches!(
                        ast.try_expr(value).unwrap().ty.peel(),
                        Type::Function { .. }
                    )
                {
                    *ast.try_expr_mut(id).unwrap() = ast.try_expr(value).unwrap().clone();
                    count += 1;
                }
            }
            assert_eq!(count, 3);
        }),
        "0"
    );
}

#[test]
fn primitive_property_write_throws_after_evaluating_value() {
    let source = include_str!("typed_value_sources/write.ts")
        .replace("s.toString = value()", "write(s, value())");
    let source = format!("function write(s: unknown, f: () => string): void {{}}\n{source}");
    assert_eq!(
        run(&source, |ast| {
            let mut count = 0;
            for id in ast.stmt_ids().unwrap() {
                let stmt = ast.try_stmt(id).unwrap().clone();
                let TypedStmtKind::Expr(expr) = stmt.kind else {
                    continue;
                };
                let TypedExprKind::Call { mangled, args, .. } =
                    ast.try_expr(expr).unwrap().kind.clone()
                else {
                    continue;
                };
                if mangled != submilli_engine::mangle::package_symbol("main", "write") {
                    continue;
                }
                let receiver_ty = ast.try_expr(args[0]).unwrap().ty.clone();
                // Declarations can retain the alias reference without its body.
                if let Type::Alias {
                    mangled,
                    package,
                    name,
                    args: type_args,
                    ..
                } = receiver_ty
                {
                    ast.try_expr_mut(args[0]).unwrap().ty = Type::AliasRef {
                        mangled,
                        package,
                        name,
                        args: type_args,
                    };
                } else if receiver_ty == Type::String {
                    // Exercise the primitive intersection used by branded strings too.
                    ast.try_expr_mut(args[0]).unwrap().ty = Type::Intersection(vec![
                        Type::String,
                        Type::Object {
                            fields: std::collections::BTreeMap::from([(
                                "__brand".into(),
                                submilli_engine::ObjectField::required(Type::StringLiteral(
                                    "id".into(),
                                )),
                            )]),
                            index: None,
                            more_indexes: vec![],
                        },
                    ]);
                }
                if ast.try_expr(args[0]).unwrap().ty.peel() == &Type::Boolean {
                    ast.try_expr_mut(args[0]).unwrap().ty = Type::Union(vec![
                        Type::Intersection(vec![
                            Type::TypeVar("T".into()),
                            Type::BooleanLiteral(false),
                        ]),
                        Type::Intersection(vec![
                            Type::TypeVar("T".into()),
                            Type::BooleanLiteral(true),
                        ]),
                    ]);
                }
                ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignField {
                    receiver: args[0],
                    value: args[1],
                    name: Ident {
                        name: "toString".into(),
                        span: stmt.span,
                    },
                    private_name: None,
                };
                count += 1;
            }
            assert_eq!(count, 8);
        }),
        "0"
    );
}

#[test]
fn unary_operators_convert_non_numeric_values() {
    let source = include_str!("typed_value_sources/unary.ts")
        .replace("+id(", "positive(")
        .replace("-id(", "negative(")
        .replace("-u", "negative(u)")
        .replace("-n", "negativeNumeric(n)");
    let source = format!(
        "function positive(x: unknown): number {{ return 0; }}\nfunction negative(x: unknown): number {{ return 0; }}\nfunction negativeNumeric(x: number | bigint): number | bigint {{ return 0; }}\n{source}"
    );
    assert_eq!(
        run(&source, |ast| {
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                let op = if mangled == submilli_engine::mangle::package_symbol("main", "positive") {
                    UnOp::Pos
                } else if mangled == submilli_engine::mangle::package_symbol("main", "negative")
                    || mangled == submilli_engine::mangle::package_symbol("main", "negativeNumeric")
                {
                    UnOp::Neg
                } else {
                    continue;
                };
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::Unary {
                    op,
                    operand: args[0],
                };
                count += 1;
            }
            assert_eq!(count, 11);
        }),
        "0"
    );
}

#[test]
fn delete_field_removes_own_properties() {
    let source = include_str!("typed_value_sources/delete.ts")
        .replace("delete o.p", "deleteMarker(o, \"p\")")
        .replace(
            "delete receiver()[\"p\"]",
            "deleteMarker(receiver(), \"p\")",
        );
    assert_eq!(run_with_delete(&source, 2), "0");
}

#[test]
fn delete_field_preserves_prototype_members() {
    let source = include_str!("typed_value_sources/delete-prototype.ts")
        .replace("delete o.p", "deleteMarker(o, \"p\")")
        .replace("delete method.p", "deleteMarker(method, \"p\")");
    let source = source.replace("delete o.next", "deleteMarker(o, \"next\")");
    assert_eq!(run_with_delete(&source, 3), "0");
}

#[test]
fn delete_field_uses_literal_property_names() {
    let mut source = include_str!("typed_value_sources/delete-keys.ts").to_owned();
    for key in ["雪", "", "get p", "1"] {
        source = source.replace(
            &format!("delete keys[\"{key}\"]"),
            &format!("deleteMarker(keys, \"{key}\")"),
        );
    }
    assert_eq!(run_with_delete(&source, 4), "0");
}

#[test]
fn delete_field_preserves_structural_equality_and_hashing() {
    // Submilli's documented structural equality differs from JS identity.
    let source = r#"
        function main(): number {
            const required = { p: 1, keep: 2 };
            deleteMarker(required, "p");
            const absent: {p?: number; keep: number} = { keep: 2 };
            if (required !== absent || absent !== required) return 1;
            const forward = new Map<object, number>();
            forward.set(required, 42);
            const reverse = new Map<object, number>();
            reverse.set(absent, 43);
            if (forward.get(absent) !== 42 || reverse.get(required) !== 43) return 2;
            const set = new Set<object>();
            set.add(required);
            if (!set.has(absent)) return 3;
            const copied = { ...required };
            if ("p" in copied || Object.hasOwn(copied, "p")) return 4;
            return 0;
        }
    "#;
    assert_eq!(run_with_delete(source, 1), "0");
}

#[test]
fn delete_field_handles_optional_views_of_builtins() {
    let source = include_str!("typed_value_sources/delete-builtins.ts")
        .replace("delete o.toString", "deleteMarker(o, \"toString\")")
        .replace("delete o.length", "deleteMarker(o, \"length\")")
        .replace("delete o.lastIndex", "deleteMarker(o, \"lastIndex\")");
    assert_eq!(run_with_delete(&source, 3), "0");
}

#[test]
fn delete_field_removes_configurable_builtin_metadata() {
    let mut source = include_str!("typed_value_sources/delete-metadata.ts").to_owned();
    for name in ["length", "index", "input", "groups"] {
        source = source.replace(
            &format!("delete o.{name}"),
            &format!("deleteMarker(o, \"{name}\")"),
        );
    }
    assert_eq!(run_with_delete(&source, 4), "0");
}

#[test]
fn deleted_match_metadata_is_checked_by_runtime_casts() {
    // Runtime-checked casts are an intentional Submilli extension to TypeScript.
    let source = r#"
        function acceptsExec(value: unknown): boolean {
            try { const checked = value as RegExpExecArray; return checked.length > 0; }
            catch { return false; }
        }
        function main(): number {
            const m = /(?<a>a)/.exec("a");
            if (m === null || !acceptsExec(m)) return 1;
            deleteMarker(m, "index");
            if (acceptsExec(m)) return 2;
            const optional = m as unknown as RegExpMatchArray;
            if (optional.index !== undefined) return 3;
            const n = /(?<a>a)/.exec("a");
            if (n === null) return 4;
            deleteMarker(n, "input");
            if (acceptsExec(n)) return 5;
            const groups = n.groups as unknown as { [key: string]: unknown };
            groups.a = 42;
            deleteMarker(n, "groups");
            const visible = n as unknown as RegExpMatchArray;
            if (visible.groups !== undefined) return 6;
            return 0;
        }
    "#;
    assert_eq!(run_with_delete(source, 3), "0");
}

fn run_with_delete(source: &str, expected_nodes: usize) -> String {
    let source = format!(
        "function deleteMarker(o: unknown, key: string): boolean {{ return true; }}\n{source}"
    );
    run(&source, move |ast| {
        let mut count = 0;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr(id).unwrap().clone();
            let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                continue;
            };
            if mangled != submilli_engine::mangle::package_symbol("main", "deleteMarker") {
                continue;
            }
            let TypedExprKind::String(name) = &ast.try_expr(args[1]).unwrap().kind else {
                panic!("literal key");
            };
            ast.try_expr_mut(id).unwrap().kind = TypedExprKind::DeleteField {
                receiver: args[0],
                name: Ident {
                    name: name.clone(),
                    span: expr.span,
                },
            };
            count += 1;
        }
        assert_eq!(count, expected_nodes);
    })
}

#[test]
fn forward_capture_reads_later_const() {
    // Infer the same binding types in declaration order, then restore the
    // authored order at the alternate-frontend boundary.
    let source = include_str!("typed_value_sources/forward-capture.ts");
    let infer_source = source.replace(
        "const read = (): number => late;\n  const late = 7;",
        "const late = 7;\n  const read = (): number => late;",
    );
    assert_eq!(
        run(&infer_source, |ast| {
            let body = ast
                .functions
                .iter()
                .find(|f| f.name.name == "main")
                .unwrap()
                .body;
            let TypedStmtKind::Block(statements) = &mut ast.try_stmt_mut(body).unwrap().kind else {
                panic!("main block")
            };
            statements.swap(0, 1);
        }),
        "7"
    );
}

#[test]
fn forward_capture_tdz_shadowing_and_block_reentry() {
    let source = include_str!("typed_value_sources/forward-capture-edges.ts")
        .replace("=> late", "=> lateMarker()")
        .replace("read ? late :", "read ? lateMarker() :");
    let source = format!("function lateMarker(): number {{ return -999; }}\n{source}");
    assert_eq!(
        run(&source, |ast| {
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if matches!(&expr.kind, TypedExprKind::Call { mangled, .. } if mangled == &submilli_engine::mangle::package_symbol("main", "lateMarker"))
                {
                    expr.kind = TypedExprKind::LocalRef {
                        ident: Ident {
                            name: "late".into(),
                            span: expr.span,
                        },
                        boxed: false,
                    };
                    count += 1;
                }
            }
            assert_eq!(count, 5);
        }),
        "0"
    );
}

#[test]
fn forward_capture_writes_check_tdz_after_rhs() {
    let source = include_str!("typed_value_sources/forward-capture-writes.ts")
        .replace("late = value()", "writeMarker(value())")
        .replace("=> late++", "=> bumpMarker()");
    let source = format!(
        "function writeMarker(n: number): void {{}}\nfunction bumpMarker(): number {{ return 0; }}\n{source}"
    );
    assert_eq!(
        run(&source, |ast| {
            let mut writes = 0;
            for id in ast.stmt_ids().unwrap() {
                let stmt = ast.try_stmt(id).unwrap().clone();
                let TypedStmtKind::Expr(expr) = stmt.kind else {
                    continue;
                };
                let TypedExprKind::Call { mangled, args, .. } =
                    ast.try_expr(expr).unwrap().kind.clone()
                else {
                    continue;
                };
                if mangled == submilli_engine::mangle::package_symbol("main", "writeMarker") {
                    ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignLocal {
                        ident: Ident {
                            name: "late".into(),
                            span: stmt.span,
                        },
                        target_ty: Type::Number,
                        value: args[0],
                        boxed: false,
                        narrowed_shadow_ty: None,
                    };
                    writes += 1;
                }
            }
            let mut bumps = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if matches!(&expr.kind, TypedExprKind::Call { mangled, .. } if mangled == &submilli_engine::mangle::package_symbol("main", "bumpMarker"))
                {
                    expr.kind = TypedExprKind::PostfixUnary {
                        op: submilli_engine::PostfixOp::Inc,
                        target: submilli_engine::PostfixTarget::Local {
                            ident: Ident {
                                name: "late".into(),
                                span: expr.span,
                            },
                            target_ty: Type::Number,
                            boxed: false,
                        },
                    };
                    bumps += 1;
                }
            }
            assert_eq!((writes, bumps), (1, 1));
        }),
        "0"
    );
}

#[test]
fn forward_capture_mutual_and_let_self_recursion() {
    let source = include_str!("typed_value_sources/forward-capture-recursion.ts")
        .replace("odd(n - 1)", "oddMarker()(n - 1)")
        .replace("fib(n - 1)", "fibMarker()(n - 1)")
        .replace("fib(n - 2)", "fibMarker()(n - 2)");
    let source = format!(
        "function oddMarker(): (n: number) => boolean {{ return (n: number): boolean => false; }}\nfunction fibMarker(): (n: number) => number {{ return (n: number): number => 0; }}\n{source}"
    );
    assert_eq!(
        run(&source, |ast| {
            let mut count = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                let TypedExprKind::Call { mangled, .. } = &expr.kind else {
                    continue;
                };
                let name = if mangled
                    == &submilli_engine::mangle::package_symbol("main", "oddMarker")
                {
                    "odd"
                } else if mangled == &submilli_engine::mangle::package_symbol("main", "fibMarker") {
                    "fib"
                } else {
                    continue;
                };
                expr.kind = TypedExprKind::LocalRef {
                    ident: Ident {
                        name: name.into(),
                        span: expr.span,
                    },
                    boxed: false,
                };
                count += 1;
            }
            assert_eq!(count, 3);
        }),
        "0"
    );
}

/// Replaces each `site(n)` marker call with site `n`'s `TemplateObject`.
fn replace_template_sites(ast: &mut TypedAst, sites: &[(Vec<Option<&str>>, Vec<&str>)]) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(id).unwrap().kind else {
            continue;
        };
        if mangled.as_str() != "main#site" {
            continue;
        }
        let TypedExprKind::Number(n) = ast.try_expr(args[0]).unwrap().kind else {
            panic!("a site marker takes a number literal");
        };
        let (cooked, raw) = &sites[n as usize - 1];
        let expr = ast.try_expr_mut(id).unwrap();
        expr.kind = TypedExprKind::TemplateObject {
            cooked: cooked.iter().map(|text| text.map(str::to_owned)).collect(),
            raw: raw.iter().map(|text| (*text).to_owned()).collect(),
        };
        expr.ty = Type::Readonly(Box::new(Type::Array(Box::new(Type::String))));
        replaced += 1;
    }
    replaced
}

/// Replaces each `newArray(n)` marker call with the call a front end writes for
/// the `new Array(n)` of `new Array(n).fill(v)`.
fn replace_new_arrays(ast: &mut TypedAst) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr_mut(id).unwrap();
        let TypedExprKind::GenericCall { mangled, args, .. } = &expr.kind else {
            continue;
        };
        if mangled.as_str() != "main#newArray" {
            continue;
        }
        expr.kind = TypedExprKind::Call {
            mangled: submilli_engine::mangle::extend(
                &submilli_engine::mangle::prelude("ArrayConstructor"),
                "withLength",
            ),
            args: args.iter().map(|arg| arg.expr).collect(),
            type_predicate: None,
        };
        replaced += 1;
    }
    replaced
}

/// The expected values are Node's for the same program, with `newArray<T>(n)`
/// written as `new Array<T>(n)`.
#[test]
fn new_array_fill_makes_copies_of_one_value() {
    let source = include_str!("typed_value_sources/new-array-fill.ts");
    assert_eq!(
        run(source, |ast| assert_eq!(replace_new_arrays(ast), 11)),
        [
            "[0,0,0,1,0,0,0,0,0,0,0,0]",
            "n,v:[[7],[7],[7]]:true",
            "[]",
            "[]",
            "[true,true]",
            "[null,null]",
            "2",
            r#"[{"a":1},{"a":1}]"#,
            "x,x,y:3:true",
            "0,2,4",
            "RangeError:Invalid array length:n",
            "RangeError:Invalid array length:n",
            "RangeError:Invalid array length:n",
            "RangeError:Invalid array length:n",
            "RangeError:Invalid array length:n",
            "RangeError:Invalid array length:n",
        ]
        .join("|")
    );
}

/// Replaces each `newArray(…)` marker call with the construct a front end
/// writes for `new Array(…)`, and each `construct(C, …)` with a dynamic one of
/// the value `C`. With `packed` false the first keep their arguments unpacked,
/// as a front end passes those of a signature without a rest parameter.
fn replace_array_constructs(ast: &mut TypedAst, packed: bool) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        let (mangled, args) = match &expr.kind {
            TypedExprKind::GenericCall { mangled, args, .. } => {
                (mangled, args.iter().map(|arg| arg.expr).collect())
            }
            TypedExprKind::Call { mangled, args, .. } => (mangled, args.clone()),
            _ => continue,
        };
        let dynamic = match mangled.as_str() {
            "main#newArray" => false,
            "main#construct" => true,
            _ => continue,
        };
        let rest = *args.last().unwrap();
        let TypedExprKind::ArrayLiteral { elements, .. } = &ast.try_expr(rest).unwrap().kind else {
            panic!("a marker's rest arguments are packed");
        };
        let elements = elements.clone();
        let values = elements
            .iter()
            .map(|element| match element {
                TypedArrayElement::Value(value) => *value,
                other => panic!("a marker takes no spread: {other:?}"),
            })
            .collect();
        let construct = if dynamic {
            ast.record_authored_arguments(expr.span, elements);
            construct_call(args[0], "Object", values, expr.span)
        } else if packed {
            construct_call(
                array_global(ast, expr.span),
                "ArrayConstructor",
                vec![rest],
                expr.span,
            )
        } else {
            let span = expr.span;
            ast.rest_packed_calls
                .remove(&(span.file.0, span.start, span.end));
            construct_call(array_global(ast, span), "ArrayConstructor", values, span)
        };
        ast.try_expr_mut(id).unwrap().kind = construct;
        replaced += 1;
    }
    replaced
}

/// A read of the prelude's constructor value `name`, such as `Array`.
fn constructor_global(name: &str, span: submilli_engine::Span) -> TypedExpr {
    TypedExpr {
        kind: TypedExprKind::GlobalRef {
            mangled: submilli_engine::mangle::prelude(name),
            name: Ident {
                name: name.into(),
                span,
            },
        },
        ty: Type::prelude_interface(format!("{name}Constructor"), Vec::new()),
        span,
    }
}

/// A read of the global `Array`.
fn array_global(ast: &mut TypedAst, span: submilli_engine::Span) -> submilli_engine::ExprId {
    ast.try_push_expr(constructor_global("Array", span))
        .unwrap()
}

/// `new receiver(…args)` through the construct signature of the prelude's
/// `interface`.
fn construct_call(
    receiver: submilli_engine::ExprId,
    interface: &str,
    args: Vec<submilli_engine::ExprId>,
    span: submilli_engine::Span,
) -> TypedExprKind {
    signature_call(
        receiver,
        interface,
        submilli_engine::Member::ConstructSignature(span),
        args,
    )
}

/// A call of `receiver` through the signature `member` of the prelude's
/// `interface`.
fn signature_call(
    receiver: submilli_engine::ExprId,
    interface: &str,
    member: submilli_engine::Member,
    args: Vec<submilli_engine::ExprId>,
) -> TypedExprKind {
    TypedExprKind::MethodCall {
        receiver,
        iface: submilli_engine::mangle::prelude(interface),
        member,
        args,
        type_predicate: None,
        private_name: None,
    }
}

/// Writes each `new Array(…)` as `Array(…)`, and returns how many there were.
fn call_array_without_new(ast: &mut TypedAst) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        if let TypedExprKind::MethodCall { iface, member, .. } =
            &mut ast.try_expr_mut(id).unwrap().kind
            && *iface == submilli_engine::mangle::prelude("ArrayConstructor")
            && let submilli_engine::Member::ConstructSignature(span) = *member
        {
            *member = submilli_engine::Member::CallSignature(span);
            replaced += 1;
        }
    }
    replaced
}

/// SUB-2628: the expected values are Node's for the same program, with
/// `newArray(…)` written as `new Array(…)` or `Array(…)` and `construct(C, …)`
/// as `new C(…)`.
#[test]
fn new_array_builds_an_array_of_its_arguments() {
    let source = include_str!("typed_value_sources/new-array-elements.ts");
    for (packed, called) in [(true, false), (false, false), (true, true), (false, true)] {
        assert_eq!(
            run(source, move |ast| {
                assert_eq!(replace_array_constructs(ast, packed), 14);
                if called {
                    assert_eq!(call_array_without_new(ast), 9);
                }
            }),
            [
                "[1,2,3]",
                r#"["a"]"#,
                "[]",
                r#"["a",1]"#,
                "[[7]]",
                "[null]",
                "1",
                "[true]",
                "x,y,z:3:true",
                r#"[1,"b"]"#,
                r#"["b"]"#,
                "[]",
                "[]",
                "RangeError:Invalid array length",
                "RangeError:Invalid array length",
                "RangeError:Invalid array length",
            ]
            .join("|"),
            "packed: {packed}, called: {called}"
        );
    }
}

/// JavaScript's error classes, which a program may call without `new`.
const ERROR_CLASSES: [&str; 6] = [
    "Error",
    "RangeError",
    "TypeError",
    "SyntaxError",
    "URIError",
    "ReferenceError",
];

/// Writes each `new E(…)` of a JavaScript error class as `E(…)`, and returns
/// how many there were.
fn call_errors_without_new(ast: &mut TypedAst) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap();
        let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
            continue;
        };
        let Some(class) = ERROR_CLASSES.into_iter().find(|class| {
            *mangled
                == submilli_engine::mangle::extend(
                    &submilli_engine::mangle::prelude(class),
                    "constructor",
                )
        }) else {
            continue;
        };
        let (span, args) = (expr.span, args.clone());
        let receiver = ast.try_push_expr(constructor_global(class, span)).unwrap();
        ast.try_expr_mut(id).unwrap().kind = signature_call(
            receiver,
            &format!("{class}Constructor"),
            submilli_engine::Member::CallSignature(span),
            args,
        );
        replaced += 1;
    }
    replaced
}

/// SUB-2953: `E(…)` builds what `new E(…)` does. The expected values are
/// Node's for the same program.
#[test]
fn errors_are_built_without_new() {
    let source = include_str!("typed_value_sources/error-without-new.ts");
    for called in [false, true] {
        assert_eq!(
            run(source, move |ast| {
                if called {
                    assert_eq!(call_errors_without_new(ast), 9);
                }
            }),
            [
                "Error:x:true:false",
                "true:true:false",
                "[]:Error",
                "TypeError: t:undefined,RangeError: r:1,SyntaxError: s:undefined,\
                 ReferenceError: f:undefined,URIError: u:undefined",
                "true:true:false:true",
                "no key:key:TypeError:true",
            ]
            .join("|"),
            "called: {called}"
        );
    }
}

/// The markers [`replace_held_errors`] replaces. Their bodies never run.
const HELD_ERROR_MARKERS: &str = r#"
    function held(name: string): unknown { return name; }
    function called(C: unknown, message: string): Error { return new Error(message); }
    function constructed(C: unknown, message: string): Error { return new Error(message); }
    function spread(C: unknown, args: [string, ErrorOptions]): Error { return new Error(); }
"#;

/// Replaces each marker of [`HELD_ERROR_MARKERS`], and returns how many there
/// were. `held("TypeError")` stands for the value `TypeError`. For a `C` typed
/// `ErrorConstructor`, `called(C, m)` stands for `C(m)`, `constructed(C, m)`
/// for `new C(m)` and `spread(C, args)` for `new C(...args)`.
fn replace_held_errors(ast: &mut TypedAst) -> usize {
    use submilli_engine::Member::{CallSignature, ConstructSignature};

    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
            continue;
        };
        let span = expr.span;
        let (member, typed, authored) = match mangled.as_str() {
            "main#held" => {
                let name = ast.try_expr(args[0]).unwrap().kind.clone();
                let TypedExprKind::String(name) = name else {
                    panic!("a marker takes the class's name");
                };
                ast.try_expr_mut(id).unwrap().kind = constructor_global(&name, span).kind;
                replaced += 1;
                continue;
            }
            "main#called" => (
                CallSignature(span),
                vec![args[1]],
                TypedArrayElement::Value(args[1]),
            ),
            "main#constructed" => (
                ConstructSignature(span),
                vec![args[1]],
                TypedArrayElement::Value(args[1]),
            ),
            "main#spread" => (
                ConstructSignature(span),
                vec![],
                TypedArrayElement::Spread(args[1]),
            ),
            _ => continue,
        };
        ast.record_authored_arguments(span, vec![authored]);
        ast.try_expr_mut(id).unwrap().kind =
            signature_call(args[0], "ErrorConstructor", member, typed);
        replaced += 1;
    }
    replaced
}

/// A variable typed `ErrorConstructor` builds the class it holds, called or
/// constructed. Options that are no object give no cause. The expected values
/// are Node's.
#[test]
fn error_constructors_held_as_values_build_their_own_class() {
    let source = format!(
        r#"{HELD_ERROR_MARKERS}
        function main(): string {{
            const lines: string[] = [];
            for (const C of [held("Error"), held("TypeError"), held("URIError")]) {{
                const a = called(C, "c");
                const b = constructed(C, "n");
                const c = spread(C, ["s", {{ cause: 4 }}]);
                lines.push(`${{String(a)}}:${{String(b)}}:${{String(c)}}:${{String(c.cause)}}`);
            }}
            const make = held("RangeError") as (message: string, options: unknown) => Error;
            lines.push(["a", "b"].map(make).map((e) => String(e) + String("cause" in e)).join(","));
            const options: unknown[] = [true, "cause", 5n, null, undefined, [1], {{ cause: 5 }}];
            lines.push(options.map((o) => String(make("o", o).cause)).join(","));
            lines.push(typeof held("Error") + String(held("Error") === held("Error")));
            return lines.join("|");
        }}
    "#
    );
    assert_eq!(
        run(&source, |ast| assert_eq!(replace_held_errors(ast), 10)),
        [
            "Error: c:Error: n:Error: s:4",
            "TypeError: c:TypeError: n:TypeError: s:4",
            "URIError: c:URIError: n:URIError: s:4",
            "RangeError: afalse,RangeError: bfalse",
            "undefined,undefined,undefined,undefined,undefined,undefined,5",
            "functiontrue",
        ]
        .join("|")
    );
}

/// An error built through a held constructor is thrown at the call, not at the
/// last of its arguments.
#[test]
fn an_error_of_a_held_constructor_is_thrown_at_the_call() {
    for marker in ["called", "constructed"] {
        let source = format!(
            "{HELD_ERROR_MARKERS}
function main(): void {{
  const C = held(\"RangeError\");
  throw {marker}(C,
    \"boom\" + String(1));
}}"
        );
        let error = try_run(&source, RuntimeConfig::default(), |ast| {
            assert_eq!(replace_held_errors(ast), 2);
        })
        .unwrap_err();
        let (sources, file) = submilli_engine::Sources::single("held.ts", &source).unwrap();
        let rendered = submilli_engine::render_backtrace(
            &error,
            &sources,
            file,
            submilli_engine::BacktraceMode::Full,
        )
        .unwrap();
        let line = source[..source.find("  throw ").unwrap()].lines().count() + 1;
        assert!(
            rendered.contains(&format!("typed-values.ts:{line}:9)  [thrown here]")),
            "{marker}: {rendered}"
        );
    }
}

/// Which constructor a variable holds is known only at run time, so the call
/// graph records no target.
#[test]
fn constructing_a_held_error_is_a_dynamic_target() {
    let source = format!(
        r#"{HELD_ERROR_MARKERS}
        function build(C: unknown): Error {{ return constructed(C, "x"); }}
        function main(): string {{ return String(build(held("TypeError"))); }}
    "#
    );
    let (sources, _) = submilli_engine::Sources::single("held.ts", &source).unwrap();
    assert_eq!(
        run(&source, move |ast| {
            assert_eq!(replace_held_errors(ast), 2);
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let authority = submilli_engine::authority::analyse(
                &submilli_engine::PackageDeclaration::with_package("main"),
                ast,
                &sources,
                prelude.iter().chain(host).chain(internal),
            )
            .unwrap();
            assert!(authority.edges.iter().any(|edge| {
                edge.caller == "main#build"
                    && edge.unresolved
                    && edge.reason.as_deref() == Some("dynamic constructor target")
            }));
        }),
        "TypeError: x"
    );
}

/// Node makes an array of three holes. An array here has none, so the
/// construct throws where the program can catch it.
#[test]
fn constructing_an_array_of_holes_throws() {
    let source = r#"
        function newArray<T>(...items: T[]): T[] { return []; }
        function construct(C: typeof Array, ...items: unknown[]): unknown[] { return []; }
        function outcome(make: () => unknown[]): string {
            try {
                return String(make().length);
            } catch (e) {
                return e.name + ":" + e.message;
            }
        }
        function main(): string {
            const C = Array;
            return outcome(() => newArray(3)) + "|" + outcome(() => construct(C, 3));
        }
    "#;
    for called in [false, true] {
        assert_eq!(
            run(source, move |ast| {
                assert_eq!(replace_array_constructs(ast, true), 2);
                if called {
                    assert_eq!(call_array_without_new(ast), 1);
                }
            }),
            ["TypeError:`new Array(3)` makes an array of holes, which arrays cannot have"; 2]
                .join("|"),
            "called: {called}"
        );
    }
}

/// The expected values are Node's, but for `one(3)`: Node makes three holes.
#[test]
fn array_held_as_a_function_builds_an_array_of_its_arguments() {
    let source = r#"
        function outcome(make: () => unknown[]): string {
            try {
                return JSON.stringify(make());
            } catch (e) {
                return e.name + ":" + e.message;
            }
        }
        function main(): string {
            const loose: unknown = Array;
            const make = loose as (...items: unknown[]) => unknown[];
            const pair = loose as (a: unknown, b: unknown) => unknown[];
            const one = loose as (a: unknown) => unknown[];
            const mapper = loose as (value: string, index: number, all: string[]) => unknown[];
            return [
                outcome(() => make("a", "b")),
                outcome(() => make()),
                outcome(() => pair(1, 2)),
                outcome(() => one("x")),
                outcome(() => one([1])),
                outcome(() => one(0)),
                outcome(() => one(3)),
                outcome(() => one(-1)),
                outcome(() => ["x", "y"].map(mapper)),
            ].join("|");
        }
    "#;
    assert_eq!(
        run(source, |_| {}),
        [
            r#"["a","b"]"#,
            "[]",
            "[1,2]",
            r#"["x"]"#,
            "[[1]]",
            "[]",
            "TypeError:`new Array(3)` makes an array of holes, which arrays cannot have",
            "RangeError:Invalid array length",
            r#"[["x",0,["x","y"]],["y",1,["x","y"]]]"#,
        ]
        .join("|")
    );
}

/// A call through a value's own type binds the arguments to the host function
/// of an overloaded member, whichever overload they match.
#[test]
fn a_live_call_of_object_assign_takes_every_source() {
    let source = r#"
        interface Assigner { assign(target: object, a: object, b: object): unknown; }
        interface Held { assign: (target: object, source: object) => unknown; }
        interface One { assign(target: object, a: object): unknown; }
        function main(): string {
            const all: Assigner = Object;
            const one: One = Object;
            const held: Held = Object;
            const assign = held.assign;
            return JSON.stringify(all.assign({ x: 1 }, { y: 2 }, { z: 3 }))
                + JSON.stringify(one.assign({ x: 1 }, { y: 2 }))
                + String(assign.length);
        }
    "#;
    assert_eq!(run(source, |_| {}), r#"{"x":1,"y":2,"z":3}{"x":1,"y":2}2"#);
}

/// Runs `new Array(length).fill(value())` where `value` throws, and catches
/// everything a program can: it returns `"caught"` once the array is built.
fn run_huge_new_array(length: &str, config: RuntimeConfig) -> wasmtime::Result<Option<String>> {
    let source = format!(
        r#"
        function newArray<T>(length: number): T[] {{ return []; }}
        function value(): number {{ throw new Error("the array is built"); }}
        function main(): string {{
            try {{
                return String(newArray<number>({length}).fill(value()).length);
            }} catch (e) {{
                return "caught";
            }}
        }}
        "#
    );
    try_run(&source, config, |ast| {
        assert_eq!(replace_new_arrays(ast), 1);
    })
}

#[test]
fn a_huge_new_array_ends_the_run_at_the_memory_cap() {
    // The largest valid lengths, on both sides of what the engine can index.
    for length in ["2 ** 28", "2 ** 31 - 1", "2 ** 31", "2 ** 32 - 1"] {
        let error = run_huge_new_array(length, RuntimeConfig::default()).unwrap_err();
        assert!(
            submilli_engine::runtime::is_memory_exhausted(&error),
            "{length}: {error:?}"
        );
    }
}

/// The fill value throws, so only building the array can spend this fuel.
#[test]
fn a_huge_new_array_pays_for_its_length() {
    let run = |fuel| {
        let config = RuntimeConfig {
            fuel,
            ..RuntimeConfig::default()
        };
        run_huge_new_array("1_000_000", config)
    };
    let error = run(5_000_000).unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::OutOfFuel),
        "{error:?}"
    );
    assert_eq!(run(15_000_000).unwrap().as_deref(), Some("caught"));
}

#[test]
fn template_objects_are_frozen_per_site_arrays_with_a_hidden_raw() {
    let source = include_str!("typed_value_sources/tagged-template.ts");
    let strings = (
        vec![Some("a"), Some("b\n"), Some("")],
        vec!["a", "b\\n", ""],
    );
    assert_eq!(
        run(source, move |ast| {
            assert_eq!(replace_template_sites(ast, &[strings.clone(), strings]), 2);
        }),
        [
            "true",
            "false",
            "a1b\n2",
            "3",
            r#"["a","b\n",""]"#,
            "0,1,2",
            "0,1,2",
            "3",
            "true",
            "true",
            r#"["a","b\\n",""]"#,
            "missing",
            "true",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "wrote",
            "wrote",
            "TypeError",
            "TypeError",
            r#"["a","b\n",""]"#,
        ]
        .join("|")
    );
}

#[test]
fn template_objects_are_one_object_per_node() {
    let source = include_str!("typed_value_sources/tagged-template-sites.ts");
    assert_eq!(
        run(source, |ast| {
            let sites = [
                (vec![Some("a")], vec!["a"]),
                (vec![None, Some("x")], vec!["\\unicode", "x"]),
                (vec![Some("a"), Some("b")], vec!["a", "b"]),
            ];
            assert_eq!(replace_template_sites(ast, &sites), 4);
            let mut deletes = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                if mangled.as_str() != "main#deleteMarker" {
                    continue;
                }
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::DeleteField {
                    receiver: args[0],
                    name: Ident {
                        name: "raw".into(),
                        span: expr.span,
                    },
                };
                deletes += 1;
            }
            assert_eq!(deletes, 1);
        }),
        r#"true|true|false|true|[null,"x"]|>a7b|TypeError|true"#
    );
}

#[test]
fn template_objects_reject_writes_where_javascript_does() {
    let source = include_str!("typed_value_sources/tagged-template-writes.ts");
    assert_eq!(
        run(source, |ast| {
            let sites = [
                (vec![Some("a")], vec!["a"]),
                (vec![Some("a"), Some("b"), Some("c")], vec!["a", "b", "c"]),
                (vec![None, Some("x")], vec!["\\u", "x"]),
            ];
            assert_eq!(replace_template_sites(ast, &sites), 3);
        }),
        [
            "wrote",
            "wrote",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "a,b,c,x/y,b,c",
            "true",
            "undefined!x",
            "TypeError",
            r#"["a","b","c"]"#,
            "TypeError",
            "false",
            "false",
            r#"["a","b","c"]"#,
        ]
        .join("|")
    );
}

#[test]
fn calls_a_saved_closure_with_an_explicit_receiver() {
    let source = include_str!("typed_value_sources/closure-receiver.ts")
        .replace("Reflect.apply(f, receiver, [x])", "f(x)")
        .replace("Reflect.apply(f, receiver, [])", "f()");
    assert_eq!(
        run(&source, |ast| {
            let mut replaced = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if let TypedExprKind::Call { mangled, args, .. } = &expr.kind
                    && matches!(mangled.as_str(), "main#applyMarker" | "main#nullMarker")
                {
                    expr.kind = TypedExprKind::CallClosure {
                        callee: args[0],
                        receiver: Some(args[1]),
                        args: args[2..].to_vec(),
                        type_args: vec![],
                    };
                    replaced += 1;
                }
            }
            assert_eq!(replaced, 5);
        }),
        "1231442"
    );
}

#[test]
fn super_get_and_super_set_dispatch_base_accessors() {
    let source = include_str!("typed_value_sources/super-accessors.ts")
        .replace("override ", "")
        .replace("(this: Base) => number", "() => number")
        .replace(
            "return super.x * 10;",
            "return superGetNumber(\"Base\", \"x\") * 10;",
        )
        .replace("super.x = v + 1;", "superSetNumber(\"Base\", \"x\", v + 1);")
        .replace(
            "() => () => super.x;",
            "() => () => superGetNumber(\"Base\", \"x\");",
        )
        .replace("() => super.x;", "() => superGetNumber(\"Base\", \"x\");")
        .replace(
            "const assigned = (super.x = v);",
            "const assigned = superAssignNumber(\"Base\", \"x\", v);",
        )
        .replace("super.x = v;", "superSetNumber(\"Base\", \"x\", v);")
        .replace(
            "return super.reader();",
            "return superGetReader(\"Base\", \"reader\")();",
        )
        .replace(
            "return String(super.pureNum) + \":\" + String(super.pureFlag);",
            "return String(superGetNumber(\"Base\", \"pureNum\")) + \":\" + String(superGetBool(\"Base\", \"pureFlag\"));",
        )
        .replace(
            "super.x += 3;",
            "superSetNumber(\"Base\", \"x\", superGetNumber(\"Base\", \"x\") + 3);",
        )
        .replace(
            "const prev = super.x++;",
            "const prev = superGetNumber(\"Base\", \"x\"); superSetNumber(\"Base\", \"x\", prev + 1);",
        )
        .replace(
            "super.maybe ??= fallback();",
            "if (superGetOpt(\"Base\", \"maybe\") === undefined) { superSetOpt(\"Base\", \"maybe\", fallback()); }",
        )
        .replace(
            "return super.maybe ?? -1;",
            "return superGetOpt(\"Base\", \"maybe\") ?? -1;",
        )
        .replace(
            "return super.x + 1000;",
            "return superGetNumber(\"Mid\", \"x\") + 1000;",
        )
        .replace("super.x = v * 2;", "superSetNumber(\"Mid\", \"x\", v * 2);")
        .replace(
            "super.maybe = v;",
            "superSetOpt(\"Base\", \"maybe\", v);",
        )
        .replace(
            "super.value = super.value + 5;",
            "superSetNumber(\"Box\", \"value\", superGetNumber(\"Box\", \"value\") + 5);",
        )
        .replace(
            "return super.value * 3;",
            "return superGetNumber(\"Box\", \"value\") * 3;",
        )
        .replace(
            "super.value = v - 1;",
            "superSetNumber(\"Box\", \"value\", v - 1);",
        )
        .replace(
            "const inner = super.value;",
            "const inner = superGetObj(\"Box\", \"value\");",
        )
        .replace(
            "super.value = { a: v.a * 2 };",
            "superSetObj(\"Box\", \"value\", { a: v.a * 2 });",
        );
    let source = format!(
        "function superGetNumber(owner: string, name: string): number {{ return 0; }}
         function superGetBool(owner: string, name: string): boolean {{ return false; }}
         function superGetReader(owner: string, name: string): () => number {{ return () => 0; }}
         function superSetNumber(owner: string, name: string, value: number): void {{}}
         function superAssignNumber(owner: string, name: string, value: number): number {{ return value; }}
         function superGetOpt(owner: string, name: string): number | undefined {{ return undefined; }}
         function superSetOpt(owner: string, name: string, value: number | undefined): void {{}}
         function superGetObj(owner: string, name: string): {{ a: number }} {{ return {{ a: 0 }}; }}
         function superSetObj(owner: string, name: string, value: {{ a: number }}): void {{}}
         {source}"
    );
    let (sources, _) = submilli_engine::Sources::single("super-accessors.ts", &source).unwrap();
    assert_eq!(
        run(&source, move |ast| {
            let (gets, sets) = replace_super_accessor_markers(ast, "main");
            assert_eq!((gets, sets), (14, 12));

            let diagnostics = submilli_engine::typechecker::rules::check_script_submilli(ast, &[])
                .expect("rules check super accessors");
            assert!(diagnostics.is_empty(), "{diagnostics:?}");

            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let declaration = submilli_engine::PackageDeclaration::with_package("main");
            let authority = submilli_engine::authority::analyse(
                &declaration,
                ast,
                &sources,
                prelude.iter().chain(host).chain(internal),
            )
            .unwrap();
            assert!(
                authority.edges.iter().any(|edge| {
                    edge.caller == "main#Mid#get#x"
                        && edge.target.as_deref() == Some("main#Base#get#x")
                        && !edge.unresolved
                }),
                "expected direct SuperGet edge: {:?}",
                authority.edges
            );
            assert!(
                authority.edges.iter().any(|edge| {
                    edge.caller == "main#Mid#set#x"
                        && edge.target.as_deref() == Some("main#Base#set#x")
                        && !edge.unresolved
                }),
                "expected direct SuperSet edge: {:?}",
                authority.edges
            );
            assert!(
                !authority.edges.iter().any(|edge| {
                    edge.caller.starts_with("main#Mid#")
                        && edge.unresolved
                        && edge.reason.as_deref()
                            == Some("virtual accessor target may be overridden")
                }),
                "super accessor must not be marked virtual/unresolved: {:?}",
                authority.edges
            );
        }),
        "20|5|100|10|10|7|8|7|7|42:true|34|35|42|42|1|1020|7|1140|123|45|57|6|15"
    );
}

#[test]
fn super_get_unwidened_primitive_return_coercions() {
    // Getters that do not read a field keep unwidened primitive slots (`f64`
    // and `i32`), exercising every boxing/coercion branch in `emit_slot_return_cast`.
    let source = r#"
        function superGetNumUnion(owner: string, name: string): number | string { return 0; }
        function superGetBoolUnion(owner: string, name: string): boolean | undefined { return undefined; }
        function superGetUnknown(owner: string, name: string): unknown { return 0; }
        function superGetVoid(owner: string, name: string): void {}
        class Base {
            get n(): number { return 42; }
            get flag(): boolean { return true; }
        }
        class Sub extends Base {
            asUnion(): string {
                const a = superGetNumUnion("Base", "n");
                const b = superGetBoolUnion("Base", "flag");
                return String(a) + "|" + String(b);
            }
            asUnknown(): string {
                const a = superGetUnknown("Base", "n");
                const b = superGetUnknown("Base", "flag");
                return String(a) + "|" + String(b);
            }
            asVoid(): void {
                return superGetVoid("Base", "n");
            }
        }
        function main(): string {
            const s = new Sub();
            s.asVoid();
            return s.asUnion() + "|" + s.asUnknown();
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            let mut replaced = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
                    continue;
                };
                if !matches!(
                    mangled.as_str(),
                    "main#superGetNumUnion"
                        | "main#superGetBoolUnion"
                        | "main#superGetUnknown"
                        | "main#superGetVoid"
                ) {
                    continue;
                }
                let TypedExprKind::String(owner_name) = &ast.try_expr(args[0]).unwrap().kind else {
                    panic!("owner marker must be a string literal");
                };
                let TypedExprKind::String(prop_name) = &ast.try_expr(args[1]).unwrap().kind else {
                    panic!("property marker must be a string literal");
                };
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::SuperGet {
                    owner: submilli_engine::mangle::package_symbol("main", owner_name),
                    name: Ident {
                        name: prop_name.clone(),
                        span: expr.span,
                    },
                };
                replaced += 1;
            }
            assert_eq!(replaced, 5);
        }),
        "42|true|42|true"
    );
}

#[test]
fn super_get_and_super_set_across_package_boundary() {
    let base_pkg = submilli_engine::compile::compile_package_checked(
        "@test/base",
        submilli_engine::ModulePath::from("lib"),
        &[submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: "
                /** Grandparent class with an inherited accessor. */
                export class GrandBase {
                    private g: number = 100;
                    get gx(): number { return this.g; }
                    set gx(v: number) { this.g = v; }
                }
                /** Base class extending GrandBase with its own accessor. */
                export class Base extends GrandBase {
                    private v: number = 10;
                    get x(): number { return this.v; }
                    set x(v: number) { this.v = v; }
                }
            ",
        }],
        &[],
    )
    .expect("compile base package");

    let source = r#"
        import { Base } from "@test/base";
        function superGetNumber(owner: string, name: string): number { return 0; }
        function superSetNumber(owner: string, name: string, value: number): void {}
        class Sub extends Base {
            get x(): number {
                return superGetNumber("Base", "x") * 4;
            }
            set x(v: number) {
                superSetNumber("Base", "x", v + 3);
            }
            get gx(): number {
                return superGetNumber("GrandBase", "gx") + 1;
            }
            set gx(v: number) {
                superSetNumber("GrandBase", "gx", v * 2);
            }
        }
        function main(): string {
            const s = new Sub();
            const first = s.x;
            s.x = 5;
            const firstG = s.gx;
            s.gx = 25;
            return String(first) + "|" + String(s.x) + "|" + String(firstG) + "|" + String(s.gx);
        }
    "#;
    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let mut deps = vec![&base_pkg.declaration];
            deps.extend(stdlib.iter());
            let request = submilli_engine::script_request(&deps);
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                source.to_owned(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;

            let (gets, sets) = replace_super_accessor_markers(&mut ast, "@test/base");
            assert_eq!((gets, sets), (2, 2));

            let (sources, _) =
                submilli_engine::Sources::single("cross-pkg-super.ts", source).unwrap();
            let declaration = submilli_engine::PackageDeclaration::with_package("main");
            let authority = submilli_engine::authority::analyse(
                &declaration,
                &ast,
                &sources,
                prelude
                    .iter()
                    .chain(host)
                    .chain(internal)
                    .chain(std::iter::once(&base_pkg.declaration)),
            )
            .unwrap();
            for caller in [
                "main#Sub#get#x",
                "main#Sub#set#x",
                "main#Sub#get#gx",
                "main#Sub#set#gx",
            ] {
                assert!(
                    authority.edges.iter().any(|edge| {
                        edge.caller == caller
                            && edge.unresolved
                            && edge.reason.as_deref()
                                == Some("external accessor body is not locally analyzable")
                    }),
                    "expected external accessor edge for {caller}: {:?}",
                    authority.edges
                );
            }

            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(std::iter::once(&base_pkg.declaration))
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                source,
                "cross-pkg-super.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();
            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let base_module = wasmtime::Module::new(&engine, &base_pkg.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &base_module,
                        declaration: &base_pkg.declaration,
                        type_info: &base_pkg.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(output, "40|32|101|51");
}

fn replace_super_accessor_markers(ast: &mut TypedAst, package: &str) -> (usize, usize) {
    let mut sets = 0;
    for id in ast.stmt_ids().unwrap() {
        let stmt = ast.try_stmt(id).unwrap().clone();
        let TypedStmtKind::Expr(expr_id) = stmt.kind else {
            continue;
        };
        let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(expr_id).unwrap().kind else {
            continue;
        };
        if !matches!(
            mangled.as_str(),
            "main#superSetNumber" | "main#superSetOpt" | "main#superSetObj"
        ) {
            continue;
        }
        let TypedExprKind::String(owner_name) = &ast.try_expr(args[0]).unwrap().kind else {
            panic!("owner marker must be a string literal");
        };
        let TypedExprKind::String(prop_name) = &ast.try_expr(args[1]).unwrap().kind else {
            panic!("property marker must be a string literal");
        };
        let owner = submilli_engine::mangle::package_symbol(package, owner_name);
        let prop = Ident {
            name: prop_name.clone(),
            span: stmt.span,
        };
        let value = args[2];
        ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::SuperSet {
            owner,
            name: prop,
            value,
        };
        sets += 1;
    }

    let mut gets = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
            continue;
        };
        if mangled.as_str() == "main#superAssignNumber" {
            let TypedExprKind::String(owner_name) = &ast.try_expr(args[0]).unwrap().kind else {
                panic!("owner marker must be a string literal");
            };
            let TypedExprKind::String(prop_name) = &ast.try_expr(args[1]).unwrap().kind else {
                panic!("property marker must be a string literal");
            };
            let owner = submilli_engine::mangle::package_symbol(package, owner_name);
            let prop = Ident {
                name: prop_name.clone(),
                span: expr.span,
            };
            let value = args[2];
            let tmp_name = Ident {
                name: format!("$super_assign_{sets}"),
                span: expr.span,
            };
            let let_stmt = ast
                .try_push_stmt(submilli_engine::TypedStmt {
                    kind: TypedStmtKind::Const {
                        name: tmp_name.clone(),
                        ty: Type::Number,
                        value,
                        doc: None,
                    },
                    span: expr.span,
                })
                .unwrap();
            let tmp_read_for_set = ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::LocalRef {
                        ident: tmp_name.clone(),
                        boxed: false,
                    },
                    span: expr.span,
                    ty: Type::Number,
                })
                .unwrap();
            let set_stmt = ast
                .try_push_stmt(submilli_engine::TypedStmt {
                    kind: TypedStmtKind::SuperSet {
                        owner,
                        name: prop,
                        value: tmp_read_for_set,
                    },
                    span: expr.span,
                })
                .unwrap();
            let tmp_read_for_result = ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::LocalRef {
                        ident: tmp_name,
                        boxed: false,
                    },
                    span: expr.span,
                    ty: Type::Number,
                })
                .unwrap();
            ast.try_expr_mut(id).unwrap().kind = TypedExprKind::Sequence {
                stmts: vec![let_stmt, set_stmt],
                result: tmp_read_for_result,
            };
            sets += 1;
            continue;
        }
        if !matches!(
            mangled.as_str(),
            "main#superGetNumber"
                | "main#superGetBool"
                | "main#superGetReader"
                | "main#superGetOpt"
                | "main#superGetObj"
        ) {
            continue;
        }
        let TypedExprKind::String(owner_name) = &ast.try_expr(args[0]).unwrap().kind else {
            panic!("owner marker must be a string literal");
        };
        let TypedExprKind::String(prop_name) = &ast.try_expr(args[1]).unwrap().kind else {
            panic!("property marker must be a string literal");
        };
        let owner = submilli_engine::mangle::package_symbol(package, owner_name);
        let prop = Ident {
            name: prop_name.clone(),
            span: expr.span,
        };
        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::SuperGet { owner, name: prop };
        gets += 1;
    }

    (gets, sets)
}

#[test]
fn super_method_call_reaches_global_prototype_to_string() {
    let source = include_str!("typed_value_sources/super-prototype-to-string.ts")
        .replace("override ", "")
        .replace(
            "\"wrapped(\" + super.toString()",
            "\"wrapped(\" + superToStringMarker(\"Error\")",
        )
        .replace(
            "\"mytype(\" + super.toString()",
            "\"mytype(\" + superToStringMarker(\"TypeError\")",
        )
        .replace(
            "\"plain(\" + super.toString()",
            "\"plain(\" + superToStringMarker(\"Object\")",
        );
    let source =
        format!("function superToStringMarker(owner: string): string {{ return \"\"; }}\n{source}");
    let expected = "wrapped(MyErr: boom)|wrapped(MyErr)|sub(wrapped(MyErr: boom))|mytype(TypeError: bad)|plain([object Object])";
    let (sources, _) =
        submilli_engine::Sources::single("super-prototype-to-string.ts", &source).unwrap();
    assert_eq!(
        run(&source, move |ast| {
            let mut replaced = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
                    continue;
                };
                if mangled.as_str() != "main#superToStringMarker" {
                    continue;
                }
                let TypedExprKind::String(owner_name) = &ast.try_expr(args[0]).unwrap().kind else {
                    panic!("owner marker must be a string literal");
                };
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::SuperMethodCall {
                    owner: submilli_engine::mangle::prelude(owner_name),
                    name: Ident {
                        name: "toString".into(),
                        span: expr.span,
                    },
                    args: vec![],
                    type_args: vec![],
                };
                replaced += 1;
            }
            assert_eq!(replaced, 3);

            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let declaration = submilli_engine::PackageDeclaration::with_package("main");
            let authority = submilli_engine::authority::analyse(
                &declaration,
                ast,
                &sources,
                prelude.iter().chain(host).chain(internal),
            )
            .unwrap();
            assert!(
                !authority.edges.iter().any(|edge| {
                    edge.unresolved
                        && edge.reason.as_deref() == Some("unresolved super-method target")
                }),
                "built-in prototype toString should resolve in authority: {:?}",
                authority.edges
            );
        }),
        expected
    );

    // Extra arguments are evaluated for their side effects and dropped, and
    // widened `unknown` return types stay valid.
    let extra_source = r#"
        let trace = 0;
        function bump(): number { trace = trace + 1; return trace; }
        function superToStringWithArg(arg: number): unknown { return ""; }
        class MyErr extends Error {
            toString(): string {
                return String(superToStringWithArg(bump()));
            }
        }
        function main(): string {
            return new MyErr("ok").toString() + "|" + String(trace);
        }
    "#;
    assert_eq!(
        run(extra_source, |ast| {
            let mut replaced = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
                    continue;
                };
                if mangled.as_str() != "main#superToStringWithArg" {
                    continue;
                }
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::SuperMethodCall {
                    owner: submilli_engine::mangle::prelude("Error"),
                    name: Ident {
                        name: "toString".into(),
                        span: expr.span,
                    },
                    args: args.clone(),
                    type_args: vec![],
                };
                replaced += 1;
            }
            assert_eq!(replaced, 1);
        }),
        "Error: ok|1"
    );
}

#[test]
fn super_accessor_and_prototype_invalid_targets_fail_cleanly() {
    fn compile_rewritten(
        source: &str,
        rewrite: impl FnOnce(&mut TypedAst) + Send + 'static,
    ) -> Result<(), submilli_engine::compiler_error::CompilerFailure> {
        let source = source.to_owned();
        std::thread::Builder::new()
            .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
            .spawn(move || {
                let (mut ast, diagnostics) =
                    submilli_engine::compile::typecheck_to_typed_ast(&source, FileId(0));
                assert!(diagnostics.is_empty(), "{diagnostics:?}");
                rewrite(&mut ast);
                let ast = submilli_engine::desugar(submilli_engine::capture(ast)?, FileId(0))?;
                let (prelude, host, internal) =
                    submilli_engine::runtime::prelude::cached_runtime_package_declarations();
                let dependencies: Vec<_> = prelude.iter().chain(host).chain(internal).collect();
                submilli_engine::codegen::codegen_with_type_info(
                    &source,
                    "invalid-super.ts",
                    FileId(0),
                    &ast,
                    &dependencies,
                )
                .map(|_| ())
            })
            .unwrap()
            .join()
            .unwrap()
    }

    // SuperGet on a setter-only accessor fails cleanly as an internal error.
    let setter_only = r#"
        function mark(): number { return 0; }
        class A { private v: number = 0; set x(v: number) { this.v = v; } }
        class B extends A { read(): number { return mark(); } }
        function main(): number { return new B().read(); }
    "#;
    assert!(matches!(
        compile_rewritten(setter_only, |ast| {
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if let TypedExprKind::Call { mangled, .. } = &expr.kind
                    && mangled.as_str() == "main#mark"
                {
                    expr.kind = TypedExprKind::SuperGet {
                        owner: submilli_engine::mangle::package_symbol("main", "A"),
                        name: Ident {
                            name: "x".into(),
                            span: expr.span,
                        },
                    };
                }
            }
        }),
        Err(submilli_engine::compiler_error::CompilerFailure::Internal { .. })
    ));

    // SuperSet on a getter-only accessor fails cleanly as an internal error.
    let getter_only = r#"
        function mark(v: number): void {}
        class A { get x(): number { return 1; } }
        class B extends A { write(v: number): void { mark(v); } }
        function main(): void { new B().write(2); }
    "#;
    assert!(matches!(
        compile_rewritten(getter_only, |ast| {
            for id in ast.stmt_ids().unwrap() {
                let stmt = ast.try_stmt(id).unwrap().clone();
                if let TypedStmtKind::Expr(expr_id) = stmt.kind
                    && let TypedExprKind::Call { mangled, args, .. } =
                        &ast.try_expr(expr_id).unwrap().kind
                    && mangled.as_str() == "main#mark"
                {
                    let value = args[0];
                    ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::SuperSet {
                        owner: submilli_engine::mangle::package_symbol("main", "A"),
                        name: Ident {
                            name: "x".into(),
                            span: stmt.span,
                        },
                        value,
                    };
                }
            }
        }),
        Err(submilli_engine::compiler_error::CompilerFailure::Internal { .. })
    ));

    // SuperGet outside a class member body fails cleanly in capture/codegen.
    let outside_class = r#"
        function mark(): number { return 0; }
        class A { get x(): number { return 1; } }
        function main(): number { return mark(); }
    "#;
    assert!(matches!(
        compile_rewritten(outside_class, |ast| {
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if let TypedExprKind::Call { mangled, .. } = &expr.kind
                    && mangled.as_str() == "main#mark"
                {
                    expr.kind = TypedExprKind::SuperGet {
                        owner: submilli_engine::mangle::package_symbol("main", "A"),
                        name: Ident {
                            name: "x".into(),
                            span: expr.span,
                        },
                    };
                }
            }
        }),
        Err(submilli_engine::compiler_error::CompilerFailure::Internal { .. })
    ));

    // SuperMethodCall { owner: user class without toString method, name: "toString" }
    // must fail cleanly instead of dispatching through the user class's vtable slot 0.
    let non_declaring_user_owner = r#"
        function mark(): string { return ""; }
        class Plain {}
        class Sub extends Plain { toString(): string { return mark(); } }
        function main(): string { return new Sub().toString(); }
    "#;
    assert!(matches!(
        compile_rewritten(non_declaring_user_owner, |ast| {
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if let TypedExprKind::Call { mangled, .. } = &expr.kind
                    && mangled.as_str() == "main#mark"
                {
                    expr.kind = TypedExprKind::SuperMethodCall {
                        owner: submilli_engine::mangle::package_symbol("main", "Plain"),
                        name: Ident {
                            name: "toString".into(),
                            span: expr.span,
                        },
                        args: vec![],
                        type_args: vec![],
                    };
                }
            }
        }),
        Err(submilli_engine::compiler_error::CompilerFailure::Internal { .. })
    ));
}

#[test]
fn field_over_prototype_shadows_base_method_and_accessor() {
    let source = include_str!("typed_value_sources/field-over-prototype.ts")
        .replace(
            "m: () => number = (): number => 2;",
            "__shadow_m: () => number = (): number => 2;",
        )
        .replace("x: number = 20;", "__shadow_x: number = 20;")
        .replace("x?: number;", "__shadow_x?: number;")
        .replace("const bound = asBase.m;", "const bound = readM(asBase);")
        .replace(
            "const spreadD = { ...d };",
            "const spreadD = { ...(d as unknown as Record<string, unknown>) };",
        )
        .replace("delete (d as { m?: () => number }).m;", "deleteM(d);")
        .replace(
            "const spreadS = { ...s };",
            "const spreadS = { ...(s as unknown as Record<string, unknown>) };",
        )
        .replace("String(spreadS.x),", r#"String(spreadS["x"]),"#);
    let source = format!(
        "function readM(_o: BaseMethod): () => number {{ return () => 0; }}\n\
         function deleteM(_o: SubMethod): boolean {{ return false; }}\n\
         {source}"
    );
    assert_eq!(
        run(&source, |ast| {
            let mut marked = 0;
            for decl in &mut ast.types {
                let submilli_engine::TypedTypeDecl::Class(class) = decl else {
                    continue;
                };
                for field in &mut class.fields {
                    if let Some(real) = field.name.name.strip_prefix("__shadow_") {
                        field.name.name = real.to_string();
                        field.over_prototype = true;
                        marked += 1;
                    }
                }
            }
            assert_eq!(marked, 3);
            let mut reads = 0;
            let mut deletes = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                match mangled.as_str() {
                    "main#readM" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::FieldAccess {
                            receiver: args[0],
                            name: Ident {
                                name: "m".into(),
                                span: expr.span,
                            },
                            private_name: None,
                        };
                        reads += 1;
                    }
                    "main#deleteM" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::DeleteField {
                            receiver: args[0],
                            name: Ident {
                                name: "m".into(),
                                span: expr.span,
                            },
                        };
                        deletes += 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(reads, 1);
            assert_eq!(deletes, 1);
        }),
        [
            r#"1|1|2|2|2|20|2|1|1|10|baseField,beforeInit,m,post,pre|baseField,beforeInit,m,post,pre|baseField,beforeInit,m,post,pre|true|true|false|true|{"baseField":10,"beforeInit":1,"post":2,"pre":1}"#,
            "10|1|false|true",
            r#"10|20|25|25|25|get,ctor:10,get|get,ctor:10,get|log,after,before,tail,x|log,after,before,tail,x|true|true|25|{"after":20,"before":10,"log":["get","ctor:10","get"],"tail":30,"x":25}"#,
            "true|true|true|log,x",
        ]
        .join(" // ")
    );
}

#[test]
fn assign_field_creates_own_property_over_prototype_method() {
    let source = include_str!("typed_value_sources/assign-over-method.ts")
        .replace("b1.m = () => 99;", "writeM(b1, () => 99);")
        .replace("b1.m = () => 77;", "writeM(b1, () => 77);")
        .replace(
            r#"b1.toString = () => "custom-b1";"#,
            r#"writeToString(b1, () => "custom-b1");"#,
        )
        .replace(
            r#"e1.toString = () => "custom-err";"#,
            r#"writeErrToString(e1, () => "custom-err");"#,
        )
        .replace("super.m = f;", "writeSuperM(this, f);")
        .replace(
            "Object.keys({ ...b1 }).join(\",\")",
            "Object.keys({ ...(b1 as unknown as Record<string, unknown>) }).join(\",\")",
        );
    let source = format!(
        "function writeM(_o: Base, _f: () => number): void {{}}\n\
         function writeSuperM(_o: Derived, _f: () => number): void {{}}\n\
         function writeToString(_o: Base, _f: () => string): void {{}}\n\
         function writeErrToString(_o: Error, _f: () => string): void {{}}\n\
         {source}"
    );
    assert_eq!(
        run(&source, |ast| {
            let mut replaced = 0;
            for id in ast.stmt_ids().unwrap() {
                let stmt = ast.try_stmt(id).unwrap();
                let TypedStmtKind::Expr(expr) = stmt.kind else {
                    continue;
                };
                let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(expr).unwrap().kind
                else {
                    continue;
                };
                let prop = match mangled.as_str() {
                    "main#writeM" | "main#writeSuperM" => "m",
                    "main#writeToString" | "main#writeErrToString" => "toString",
                    _ => continue,
                };
                ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignField {
                    receiver: args[0],
                    value: args[1],
                    name: Ident {
                        name: prop.into(),
                        span: stmt.span,
                    },
                    private_name: None,
                };
                replaced += 1;
            }
            assert_eq!(replaced, 5);
        }),
        [
            "99|990|1|10|true|false|true|true|a,m|a,m|a,m",
            "770|a,m",
            r#"custom-b1|custom-b1|[object Object]|[object Object]|true|false|a,m,toString|{"a":1}"#,
            "custom-err|custom-err|Error: ok|true|false",
            "55|550|10|true|a,extra,m",
            "42|false",
            "0,2,b,a|0,2,b,a|0,2,b,a",
        ]
        .join(" // ")
    );
}

#[test]
fn accessor_half_redeclared_alone_clears_inherited_half() {
    let source = include_str!("typed_value_sources/accessor-half-redeclared.ts");
    assert_eq!(
        run(source, |_| {}),
        r#"123|10|true|true|true|true|false|{"held":10,"last":123}|99|99|99|TypeError|TypeError|TypeError|10|true|false|{"held":10}"#
    );
}

#[test]
fn cross_package_field_over_prototype_and_method_assign() {
    use submilli_engine::TypeKind;

    let lib_source = r#"
/** Base class with a prototype method. */
export class Base {
  a: number = 1;
  before: number = 0;

  constructor() {
    this.before = this.m();
  }

  m(): number {
    return 1;
  }

  call(): number {
    return this.m() * 10;
  }
}

/** Subclass with an over-prototype field. */
export class ExportedSub extends Base {
  __shadow_m: () => number = (): number => 2;
  tail: number = 3;
}
"#;

    let app_source = r#"
import { Base, ExportedSub } from "@test/proto";

function writeM(_o: Base, _f: () => number): void {}

class LocalGrandChild extends ExportedSub {
  gc: number = 4;
}

class LocalSub extends Base {
  __shadow_m: () => number = (): number => 5;
}

export function main(): string {
  const es = new ExportedSub();
  const esBase: Base = es;
  const gc = new LocalGrandChild();
  const ls = new LocalSub();
  const b1 = new Base();
  const b2 = new Base();
  writeM(b1, () => 99);
  return [
    String(es.before),
    String(es.call()),
    String(esBase.m()),
    Object.keys(es).join(","),
    String(gc.before),
    String(gc.call()),
    Object.keys(gc).join(","),
    String(ls.before),
    String(ls.call()),
    Object.keys(ls).join(","),
    String(b1.call()),
    String(b2.call()),
    String(Object.hasOwn(b1, "m")),
    String(Object.hasOwn(b2, "m")),
  ].join("|");
}
"#;

    // `ExportedSub.m` and `LocalSub.m` are marked `over_prototype: true`.
    let result = run_two_packages(
        "@test/proto",
        lib_source,
        app_source,
        |lib_ast, lib_decl| {
            rename_shadow_fields(lib_ast, 1);
            for sym in lib_decl
                .types
                .values_mut()
                .chain(lib_decl.runtime_types.values_mut())
            {
                if let TypeKind::Class { fields, .. } = &mut sym.kind
                    && let Some(mut sig) = fields.remove("__shadow_m")
                {
                    sig.over_prototype = true;
                    fields.insert("m".to_string(), sig);
                }
            }
        },
        |app_ast| {
            rename_shadow_fields(app_ast, 1);
            for id in app_ast.stmt_ids().unwrap() {
                let stmt = app_ast.try_stmt(id).unwrap();
                let TypedStmtKind::Expr(expr) = stmt.kind else {
                    continue;
                };
                let TypedExprKind::Call { mangled, args, .. } =
                    &app_ast.try_expr(expr).unwrap().kind
                else {
                    continue;
                };
                if mangled.as_str() == "main#writeM" {
                    app_ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignField {
                        receiver: args[0],
                        value: args[1],
                        name: Ident {
                            name: "m".into(),
                            span: stmt.span,
                        },
                        private_name: None,
                    };
                }
            }
        },
    );

    assert_eq!(
        result,
        "1|20|2|a,before,m,tail|1|20|a,before,m,tail,gc|1|50|a,before,m|990|10|true|false"
    );
}

#[test]
fn abstract_member_across_package_boundary() {
    use submilli_engine::TypeKind;

    // The library's members commented `abstract` are marked so in both its
    // TypedAst and its declaration, which the app's codegen rebuilds the
    // layout from.
    let lib_source = r#"
/** A shape with an abstract area and label. */
export class Shape {
  area(): number { return -1; } // abstract
  get label(): string { return "placeholder"; } // abstract
  describe(): string { return String(this.area()) + ":" + this.label; }
  run(): string {
    try {
      return String(this.area());
    } catch (e) {
      return e instanceof TypeError ? "TypeError" : "other";
    }
  }
}

/** A base with a concrete method. */
export class Base0 {
  m(): number { return 1; }
}

/** An abstract method over the inherited one. */
export class Mid0 extends Base0 {
  m(): number { return -1; } // abstract
  call(): number { return this.m(); }
}

/** The library's own implementation. */
export class LibSq extends Shape {
  __shadow_area: () => number = (): number => 4;
  get label(): string { return "libsq"; }
}

/** An accessor pair. */
export class A7 {
  _x: number = 1;
  get x(): number { return this._x; }
  set x(v: number) { this._x = v; }
}

/** An abstract getter beside a concrete setter, over the pair. */
export class B7 extends A7 {
  get x(): number { return -1; } // abstract
  set x(v: number) { this._x = v * 2; }
  readX(): unknown { return this.x; }
}

/** An abstract getter beside a concrete setter, with nothing below. */
export class R7 {
  seen: number = 0;
  get y(): number { return -1; } // abstract
  set y(v: number) { this.seen = v; }
  readY(): unknown { return this.y; }
}

/** A method with one parameter. */
export class Base8 {
  m(x: number): number { return x; }
}

/** An abstract redeclaration with another calling convention. */
export class Mid8 extends Base8 {
  m(x: number, y?: number): number { return -1; } // abstract
  call(): number { return this.m(1, 2); }
}

/** The library's own subclass, whose vtable holds the library's thunk. */
export class LibBare8 extends Mid8 {}

/** A concrete getter beside an abstract setter, with nothing below. */
export class R9 {
  _v: number = 1;
  get v(): number { return this._v; }
  set v(x: number) {} // abstract
  readV(): unknown { return this.v; }
}
"#;
    let app_source = r#"
import { Shape, Mid0, LibSq, B7, R7, Base8, Mid8, LibBare8, R9 } from "@test/abstract";

class Sq extends Shape {
  side: number = 3;
  __shadow_area: () => number = (): number => this.side * this.side;
  __shadow_label: string = "sq";
}

class Circle extends Shape {
  area(): number { return 7; }
  get label(): string { return "circle"; }
}

class Bare extends Shape {}

class Leaf extends Mid0 {}

class Leaf2 extends LibSq {}

class C7 extends B7 {}

class C8 extends R7 {}

class Impl8 extends Mid8 {
  m(x: number, y?: number): number { return x + (y ?? 0); }
}

class Bare8 extends Mid8 {}

class AppMid8 extends Base8 {
  m(x: number, y?: number): number { return -1; } // abstract
  call(): number { return this.m(1, 2); }
}

class AppImpl8 extends AppMid8 {
  m(x: number, y?: number): number { return x * 10 + (y ?? 0); }
}

class AppBare8 extends AppMid8 {}

class S9 extends R9 {}

class T9 extends R9 {
  set v(x: number) { this._v = x * 2; }
}

export function main(): string {
  const bare = new Bare();
  const leaf = new Leaf();
  const c7 = new C7();
  c7.x = 3;
  const c8 = new C8();
  c8.y = 4;
  const i8 = new Impl8();
  const s9 = new S9();
  let written = "ok";
  try {
    s9.v = 4;
  } catch (e) {
    written = e instanceof TypeError ? "TypeError" : "other";
  }
  const t9 = new T9();
  t9.v = 3;
  return [
    new Sq().describe(),
    new Circle().describe(),
    new LibSq().describe(),
    new Leaf2().describe(),
    bare.run(),
    String("area" in bare),
    String("label" in bare),
    String(leaf.call()),
    String("m" in leaf),
    String(c7.readX()),
    String(c7._x),
    String("x" in c7),
    String(c8.readY()),
    String(c8.seen),
    String(Object.hasOwn(c8, "y")),
    String((i8 as Mid8).m(1, 2)),
    String(i8.call()),
    String(new Bare8().call()),
    String((new LibBare8() as Mid8).m(1, 2)),
    String((new AppImpl8() as AppMid8).m(1, 2)),
    String(new AppImpl8().call()),
    String((new AppBare8() as AppMid8).m(1, 2)),
    written,
    String(s9.readV()),
    String(t9.readV()),
    String(t9._v),
  ].join("|");
}
"#;
    let result = run_two_packages(
        "@test/abstract",
        lib_source,
        app_source,
        |lib_ast, lib_decl| {
            use submilli_engine::AccessorKind::{Get, Set};
            for (class, member, kind) in [
                ("Shape", "area", None),
                ("Shape", "label", None),
                ("Mid0", "m", None),
                ("Mid8", "m", None),
                ("B7", "x", Some(Get)),
                ("R7", "y", Some(Get)),
                ("R9", "v", Some(Set)),
            ] {
                mark_class_member_abstract(lib_ast, class, member, kind);
                mark_declared_member_abstract(lib_decl, class, member, kind);
            }
            rename_shadow_fields(lib_ast, 1);
            for sym in lib_decl
                .types
                .values_mut()
                .chain(lib_decl.runtime_types.values_mut())
            {
                if let TypeKind::Class { fields, .. } = &mut sym.kind
                    && let Some(mut sig) = fields.remove("__shadow_area")
                {
                    sig.over_prototype = true;
                    fields.insert("area".to_string(), sig);
                }
            }
        },
        |app_ast| {
            mark_class_member_abstract(app_ast, "AppMid8", "m", None);
            rename_shadow_fields(app_ast, 2);
        },
    );
    assert_eq!(
        result,
        "9:sq|7:circle|4:libsq|4:libsq|TypeError|false|false|1|true|undefined|6|true|undefined|4|false|3|3|1|1|12|12|1|TypeError|1|undefined|6"
    );
}

/// Compiles `lib_source` as package `lib_name` and `app_source` as a script
/// importing it, letting `edit_lib` and `edit_app` change the TypedAsts (and
/// the library's declaration) before codegen, then links and runs `main`.
fn run_two_packages(
    lib_name: &'static str,
    lib_source: &'static str,
    app_source: &'static str,
    edit_lib: impl FnOnce(&mut TypedAst, &mut submilli_engine::PackageDeclaration) + Send + 'static,
    edit_app: impl FnOnce(&mut TypedAst) + Send + 'static,
) -> String {
    use submilli_engine::FrontEnd;
    use submilli_engine::front_end::EngineFrontEnd;
    use submilli_engine::runtime::{
        LinkedPackageModule, StoreData, Vfs, install_package_modules_async, install_runtime_async,
        install_tenant_limits,
    };
    use submilli_engine::{
        ModulePath, PackageSourceModule, Sources, compile_package, dispatch_main_async,
    };
    use wasmtime::{Linker, Module};

    std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let runtime_deps: Vec<_> = prelude.iter().chain(host).chain(internal).collect();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib_refs: Vec<_> = stdlib.iter().collect();

            let lib_modules = vec![PackageSourceModule {
                path: ModulePath::from("lib"),
                source: lib_source,
            }];
            let mut lib_decl =
                compile_package(lib_name, ModulePath::from("lib"), &lib_modules, &[])
                    .expect("placeholder lib package compiles")
                    .declaration;
            let (mut lib_ast, lib_diags) = submilli_engine::compile::typecheck_package_to_typed_ast(
                lib_name,
                ModulePath::from("lib"),
                &lib_modules,
            );
            assert!(lib_diags.is_empty(), "{lib_diags:?}");
            edit_lib(&mut lib_ast, &mut lib_decl);
            let lib_ast =
                submilli_engine::desugar(submilli_engine::capture(lib_ast).unwrap(), FileId(0))
                    .unwrap();
            let (lib_sources, _) = Sources::single("lib.ts", lib_source).unwrap();
            let lib_gen = submilli_engine::codegen::codegen_package_with_type_info(
                &lib_sources,
                FileId(0),
                &lib_ast,
                &runtime_deps,
            )
            .unwrap();

            let deps_slice = [&lib_decl];
            let mut request = submilli_engine::front_end::script_request(&stdlib_refs);
            request.dependencies = &deps_slice;
            let checked = EngineFrontEnd
                .parse_script(app_source.to_string(), FileId(0))
                .check(&request)
                .unwrap();
            let mut app_ast = checked.typed_ast;
            edit_app(&mut app_ast);
            let app_ast =
                submilli_engine::desugar(submilli_engine::capture(app_ast).unwrap(), FileId(0))
                    .unwrap();
            let mut app_deps = runtime_deps;
            app_deps.push(&lib_decl);
            let app_gen = submilli_engine::codegen::codegen_with_type_info(
                app_source,
                "app.ts",
                FileId(0),
                &app_ast,
                &app_deps,
            )
            .unwrap();

            let config = RuntimeConfig::default();
            let engine = config.engine_async().unwrap();
            let data = StoreData::with_vfs("cross-pkg".into(), Vfs::none());
            let mut store = config.store_async(&engine, data).unwrap();
            install_tenant_limits(&mut store);
            let mut linker = Linker::new(&engine);
            let lib_mod = Module::new(&engine, &lib_gen.wasm).unwrap();
            let app_mod = Module::new(&engine, &app_gen.wasm).unwrap();
            let linked = [LinkedPackageModule {
                module: &lib_mod,
                declaration: &lib_decl,
                type_info: &lib_gen.type_info,
            }];
            pollster::block_on(async {
                install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                install_package_modules_async(&mut linker, &mut store, &linked)
                    .await
                    .unwrap();
                store
                    .data_mut()
                    .install_type_info(app_gen.type_info.clone());
                let instance = linker
                    .instantiate_async(&mut store, &app_mod)
                    .await
                    .unwrap();
                dispatch_main_async(&mut store, &instance)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn own_over_prototype_edge_cases() {
    let source = r#"
class Base {
  baseVal: number = 7;
  before: number = 0;

  constructor() {
    this.before = this.m();
  }

  m(): number {
    return 1;
  }

  add(n: number): number {
    return n + 10;
  }

  boxed(): { unseenEdgeField: number } {
    return { unseenEdgeField: this.m() };
  }

  toString(): string {
    return "base-str";
  }
}

class ParamSub extends Base {
  constructor(public __shadow_m: () => number) {
    super();
  }
}

class ToStringSub extends Base {
  __shadow_toString: () => string = (): string => "own-str";
}

class AccBase {
  held: number = 10;

  get x(): number {
    return this.held;
  }

  set x(v: number) {
    this.held = v;
  }
}

class UninitAccSub extends AccBase {
  __shadow_x?: number;
}

class AltGet extends AccBase {
  get x(): number {
    return 20;
  }
}

class AltSet extends AltGet {
  last: number = 0;
  set x(v: number) {
    this.last = v;
  }
}

class AltLeaf extends AltSet {}

function callGeneric<T extends Base>(v: T): number {
  return v.boxed().unseenEdgeField;
}

function callOptional(v: Base | null): number | undefined {
  return v?.boxed().unseenEdgeField;
}

function catchTypeError(fn: () => void): string {
  try {
    fn();
    return "ok";
  } catch (e) {
    return e instanceof TypeError ? "TypeError" : "other";
  }
}

function writeM(_o: Base, _f: () => number): void {}
function deleteM(_o: Base): boolean {
  return false;
}

export function main(): string {
  // 1. Parameter property with over_prototype: true
  const ps = new ParamSub(() => 42);
  const psBase: Base = ps;
  const paramRes = [String(ps.before), String(psBase.m()), String(callGeneric(ps))];

  // 2. Generic/optional receiver + Base.toString shadowed by over_prototype field
  const ts = new ToStringSub();
  const toStrRes = [
    ts.toString(),
    String(ts),
    `${ts}`,
    String(callGeneric(ts)),
    String(callOptional(ps)),
  ];

  // 3. Spread of class with toString method must NOT invoke class method on plain object
  const plainSpread = { ...(new Base() as unknown as Record<string, unknown>) };
  const spreadToString = String(plainSpread);

  // 4. Shadowed method slots do not break structural equality or symmetry on spread objects
  const f = (): number => 99;
  const o1 = { ...(new Base() as unknown as Record<string, unknown>) };
  o1["m"] = f;
  const o2 = { ...(new Base() as unknown as Record<string, unknown>) };
  o2["m"] = f;
  const bSym = new Base();
  const symLeft: Record<string, unknown> = {
    baseVal: 7,
    before: 1,
    m: (bSym as unknown as Record<string, unknown>)["m"],
  };
  const symRight = { ...(bSym as unknown as Record<string, unknown>), z: 99 };
  const spreadEq = [
    String(o1 === o2),
    String(symLeft === symRight),
    String(symRight === symLeft),
  ].join("|");

  // 5. Dynamic index write, Object.assign, delete + Object.assign non-resurrection,
  //    re-assign, non-arrow `this` function, callee-before-arg order, Error#toJson,
  //    two-operand spread precedence, and non-callable overrides
  const b = new Base();
  const rec = b as unknown as Record<string, unknown>;
  rec["m"] = () => 88;
  const afterDyn = b.m();
  Object.assign(b, { m: () => 77 });
  const afterAssign = b.m();
  deleteM(b);
  Object.assign(b, new Base());
  const assignAfterDeleteHasOwn = Object.hasOwn(b, "m");
  const afterDel = b.m();
  writeM(b, () => 66);
  const afterReassign = b.m();
  rec["m"] = function (this: Base): number {
    return this.baseVal + 100;
  };
  const thisMethodVal = b.m();
  let protoArgCount = 0;
  const protoToOwnVal = b.add(
    (() => {
      protoArgCount += 1;
      rec["add"] = (n: number): number => n + 2000;
      return 5;
    })(),
  );
  const afterProtoToOwnVal = b.add(5);
  let ownArgCount = 0;
  rec["add"] = (n: number): number => n + 1000;
  const ownToOwnVal = b.add(
    (() => {
      ownArgCount += 1;
      rec["add"] = (n: number): number => n + 3000;
      return 5;
    })(),
  );
  const afterOwnToOwnVal = b.add(5);
  const errCustom = new Error("boom");
  (errCustom as unknown as Record<string, unknown>)["toJson"] = () => '"custom-err-json"';
  const errToJson = JSON.stringify(errCustom);
  const spreadBaseSub = {
    ...(new Base() as unknown as Record<string, unknown>),
    ...(ps as unknown as Record<string, unknown>),
  };
  const spreadSubBase = {
    ...(ps as unknown as Record<string, unknown>),
    ...(new Base() as unknown as Record<string, unknown>),
  };
  const spreadPrec = [
    String((spreadBaseSub["m"] as () => number)()),
    String((spreadSubBase["m"] as () => number)()),
  ].join(",");
  rec["m"] = 123;
  const callNonCallable = catchTypeError(() => {
    b.m();
  });
  rec["toString"] = "not-a-fn";
  const nonFnToString = catchTypeError(() => {
    String(b);
  });

  // 6. Uninitialized over_prototype field reads as undefined and rejects number methods cleanly
  const u: AccBase = new UninitAccSub();
  const uninitReadIsUndef = String((u.x as unknown) === undefined);
  const uninitReadErr = catchTypeError(() => {
    const _s: string = u.x.toFixed(0);
    if (_s === "never") {
      throw new Error("unreachable");
    }
  });

  // 7. 3-level alternating accessor halves + postfix on getter-only via interface + interface cast
  const leaf = new AltLeaf();
  const leafBase: AccBase = leaf;
  leafBase.x = 55;
  const altGetIface: { x: number } = new AltGet() as unknown as { x: number };
  const postfixErr = catchTypeError(() => {
    altGetIface.x++;
  });
  const castErr = catchTypeError(() => {
    const _v = leaf as unknown as { x: number };
    if (_v.x === 999) {
      throw new Error("unreachable");
    }
  });

  // 8. Integer-key boundary ordering (2^32-1, "01", "-1" are non-indices; overwrite keeps position)
  const boundary: Record<string, number> = {};
  boundary["4294967295"] = 1;
  boundary["01"] = 2;
  boundary["-1"] = 3;
  boundary["10"] = 4;
  boundary["2"] = 5;
  boundary["0"] = 6;
  const boundarySpread = { ...boundary, ["01"]: 99 };
  const boundaryKeys = [
    Object.keys(boundary).join(","),
    Object.keys(boundarySpread).join(","),
  ];

  return [
    paramRes.join("|"),
    toStrRes.join("|"),
    spreadToString,
    spreadEq,
    [
      String(afterDyn),
      String(afterAssign),
      String(assignAfterDeleteHasOwn),
      String(afterDel),
      String(afterReassign),
      String(thisMethodVal),
      `${protoArgCount}:${protoToOwnVal}:${afterProtoToOwnVal}/${ownArgCount}:${ownToOwnVal}:${afterOwnToOwnVal}`,
      errToJson,
      spreadPrec,
      callNonCallable,
      nonFnToString,
    ].join("|"),
    [uninitReadIsUndef, uninitReadErr].join("|"),
    [String(leaf.last), String((leafBase.x as unknown) === undefined), postfixErr, castErr].join(
      "|",
    ),
    boundaryKeys.join("|"),
  ].join(" // ");
}
"#;
    assert_eq!(
        run(source, |ast| {
            let mut marked = 0;
            for decl in &mut ast.types {
                let submilli_engine::TypedTypeDecl::Class(class) = decl else {
                    continue;
                };
                for field in &mut class.fields {
                    if let Some(real) = field.name.name.strip_prefix("__shadow_") {
                        field.name.name = real.to_string();
                        field.over_prototype = true;
                        marked += 1;
                    }
                }
                if let Some(ctor) = &mut class.constructor {
                    for param in &mut ctor.params {
                        if let Some(real) = param.name.name.strip_prefix("__shadow_") {
                            param.name.name = real.to_string();
                        }
                    }
                }
            }
            assert_eq!(marked, 3);
            for id in ast.stmt_ids().unwrap() {
                let stmt = ast.try_stmt(id).unwrap();
                let TypedStmtKind::Expr(expr) = stmt.kind else {
                    continue;
                };
                let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(expr).unwrap().kind
                else {
                    continue;
                };
                if mangled.as_str() == "main#writeM" {
                    ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignField {
                        receiver: args[0],
                        value: args[1],
                        name: Ident {
                            name: "m".into(),
                            span: stmt.span,
                        },
                        private_name: None,
                    };
                }
            }
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                if mangled.as_str() == "main#deleteM" {
                    ast.try_expr_mut(id).unwrap().kind = TypedExprKind::DeleteField {
                        receiver: args[0],
                        name: Ident {
                            name: "m".into(),
                            span: expr.span,
                        },
                    };
                }
            }
        }),
        [
            "1|42|42",
            "own-str|own-str|own-str|1|42",
            "[object Object]",
            "true|false|false",
            r#"88|77|false|1|66|107|1:15:2005/1:1005:3005|"custom-err-json"|42,42|TypeError|TypeError"#,
            "true|TypeError",
            "55|true|TypeError|TypeError",
            "0,2,10,4294967295,01,-1|0,2,10,4294967295,01,-1",
        ]
        .join(" // ")
    );
}

#[test]
fn abstract_property_defines_no_storage_until_subclass_defines_it() {
    let source = r#"
        class Shape {
            x: number = 0;
            inBase: boolean;
            ownInBase: boolean;
            keysInBase: string;
            spreadInBase: string;
            jsonInBase: string;
            constructor() {
                this.inBase = "x" in this;
                this.ownInBase = Object.hasOwn(this, "x");
                this.keysInBase = Object.keys(this).join(",");
                const view: { x?: number; inBase: boolean } = this;
                this.spreadInBase = Object.keys({ ...view }).join(",");
                this.jsonInBase = JSON.stringify(this);
            }
            hasX(): boolean { return "x" in this; }
            readX(): number { return this.x; }
            writeX(v: number): void { this.x = v; }
            bumpX(): number { return this.x++; }
        }

        class Pt extends Shape {
            y: number = 2;
            x: number = 1;
        }

        class GrandPt extends Pt {}

        class ParamPt extends Shape {
            constructor(public x: number) {
                super();
            }
        }

        class InitInCtor extends Shape {
            y: number = 2;
            beforeWrite: boolean;
            constructor(v: number) {
                super();
                this.beforeWrite = "x" in this;
                this.x = v;
            }
        }

        class Mid extends Shape {
            x: number = 0;
        }

        class Leaf extends Mid {
            x: number = 99;
        }

        function readOptional(s: Shape | undefined): number | undefined {
            return s?.x;
        }

        class ShapeZ {
            z: number = 0;
            readZ(): number { return this.z; }
        }

        class PtZ extends ShapeZ {
            y: number = 2;
            z: number = 1;
        }

        class ShapeMaybe {
            u: number | undefined = undefined;
            inBase: boolean;
            constructor() {
                this.inBase = "u" in this;
            }
        }

        class UninitSub extends ShapeMaybe {
            u: number | undefined;
        }

        // `assert` doesn't narrow the property a call reads.
        function current(value: number): number { return value; }

        function main(): string {
            const pt = new Pt();
            const sPt: Shape = pt;
            assert(!pt.inBase, "Pt: 'x' in this is false in base ctor");
            assert(!pt.ownInBase, "Pt: hasOwn is false in base ctor");
            assert(!pt.keysInBase.includes("x"), "Pt: Object.keys omits x in base ctor");
            assert(!pt.spreadInBase.includes("x"), "Pt: spread omits x in base ctor");
            assert(!pt.jsonInBase.includes('"x"'), "Pt: JSON omits x in base ctor");
            assert(sPt.hasX() && Object.hasOwn(pt, "x"), "Pt: x present after subclass init");
            assert(sPt.readX() === 1 && current(pt.x) === 1, "Pt: read through base and subclass");
            sPt.writeX(10);
            assert(current(pt.x) === 10 && sPt.readX() === 10, "Pt: write through base");
            assert(sPt.bumpX() === 10 && current(pt.x) === 11, "Pt: postfix through base");
            assert(readOptional(sPt) === 11 && readOptional(undefined) === undefined, "Pt: optional chain");
            assert(Object.keys(pt).includes("x"), "Pt: Object.keys includes x");
            const ptView: { x: number; y: number } = pt;
            assert(Object.keys({ ...ptView }).includes("x"), "Pt: spread includes x");
            assert(JSON.stringify(pt).includes('"x":11'), "Pt: JSON includes x");

            const gp = new GrandPt();
            assert(!gp.inBase && gp.readX() === 1 && Object.hasOwn(gp, "x"), "GrandPt: absent in base ctor, present after");

            const pp = new ParamPt(7);
            assert(!pp.inBase && pp.readX() === 7 && Object.hasOwn(pp, "x"), "ParamPt");

            const ic = new InitInCtor(42);
            const sIc: Shape = ic;
            assert(!ic.inBase && !ic.beforeWrite, "InitInCtor: absent until constructor write");
            assert(sIc.hasX() && Object.hasOwn(ic, "x"), "InitInCtor: present after constructor write");
            assert(sIc.readX() === 42 && ic.x === 42, "InitInCtor: read value");
            const icKeys = Object.keys(ic);
            assert(icKeys.indexOf("y") >= 0 && icKeys.indexOf("x") > icKeys.indexOf("y"), "InitInCtor: x inserted after y");
            assert(new InitInCtor(1) === new InitInCtor(1), "InitInCtor: structural equality matches equal x");
            assert(new InitInCtor(1) !== new InitInCtor(2), "InitInCtor: structural equality distinguishes different x");
            assert((new InitInCtor(1) as unknown) !== ({ y: 2, x: 1 } as unknown), "InitInCtor: class != plain object");
            const icMap = new Map<InitInCtor, string>();
            icMap.set(new InitInCtor(1), "one");
            icMap.set(new InitInCtor(2), "two");
            assert(icMap.size === 2 && icMap.get(new InitInCtor(1)) === "one" && icMap.get(new InitInCtor(2)) === "two", "InitInCtor: Map hash+equals");
            sIc.writeX(50);
            assert(sIc.bumpX() === 50 && sIc.readX() === 51 && readOptional(sIc) === 51, "InitInCtor: write/bump/chain");

            const leaf = new Leaf();
            assert(!leaf.inBase && leaf.readX() === 99, "Mid->Leaf multi-level abstract");

            const ptz = new PtZ();
            assert(Object.keys(ptz).join(",") === "y,z", "PtZ: z not pinned into base prefix");
            assert(ptz.readZ() === 1, "PtZ: readZ");

            const us = new UninitSub();
            assert(!us.inBase, "UninitSub: absent in base ctor");
            assert("u" in us && Object.hasOwn(us, "u") && Object.keys(us).includes("u"), "UninitSub: defined at subclass field init");
            assert(us.u === undefined, "UninitSub: value is undefined");

            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            mark_class_field_abstract(ast, "Shape", "x");
            mark_class_field_abstract(ast, "Mid", "x");
            mark_class_field_abstract(ast, "ShapeZ", "z");
            mark_class_field_abstract(ast, "ShapeMaybe", "u");
        }),
        "ok"
    );
}

#[test]
fn abstract_property_implemented_by_subclass_accessor() {
    let source = r#"
        class Shape {
            x: number = 0;
            inBase: boolean;
            ownInBase: boolean;
            keysInBase: string;
            constructor() {
                this.inBase = "x" in this;
                this.ownInBase = Object.hasOwn(this, "x");
                this.keysInBase = Object.keys(this).join(",");
            }
            readX(): number { return this.x; }
            writeX(v: number): void { this.x = v; }
            bumpX(): number { return this.x++; }
        }

        class Computed extends Shape {
            private v: number = 10;
            get _x(): number { return this.v; }
            set _x(n: number) { this.v = n; }
        }

        class ReadOnlyComputed extends Shape {
            get _x(): number { return 77; }
        }

        class WriteOnlyComputed extends Shape {
            last: number = 0;
            set _x(n: number) { this.last = n; }
        }

        function readOptional(s: Shape | undefined): number | undefined {
            return s?.x;
        }

        function writeGeneric<T extends Shape>(s: T, v: number): void {
            s.x = v;
        }

        function readGenericOpt<T extends Shape>(s: T | undefined): number | undefined {
            return s?.x;
        }

        function readReadonly<T extends Shape>(target: Readonly<T>): number {
            return target.x;
        }

        function readNested<T extends { s: Shape }>(holder: T): number {
            return holder.s.x;
        }

        function main(): string {
            const c = new Computed();
            const s: Shape = c;
            assert(c.inBase, "Computed: prototype getter makes 'x' in this true in base ctor");
            assert(!c.ownInBase, "Computed: hasOwn is false in base ctor");
            assert(!c.keysInBase.includes("x"), "Computed: Object.keys omits x in base ctor");
            assert("x" in c && !Object.hasOwn(c, "x"), "Computed: prototype accessor, not own property");
            assert(!Object.keys(c).includes("x"), "Computed: Object.keys omits x");
            const cView: { x?: number; inBase: boolean } = c;
            assert(!Object.keys({ ...cView }).includes("x"), "Computed: spread omits x");
            assert(s.readX() === 10 && readOptional(s) === 10, "Computed: getter via base");
            s.writeX(25);
            assert(s.readX() === 25 && !Object.hasOwn(c, "x"), "Computed: setter via base keeps no own property");
            assert(s.bumpX() === 25 && s.readX() === 26, "Computed: postfix via base uses getter+setter");
            writeGeneric(c, 40);
            assert(readGenericOpt(c) === 40 && !Object.hasOwn(c, "x"), "Computed: generic receiver write+read");

            const ro = new ReadOnlyComputed();
            const sRo: Shape = ro;
            assert(sRo.readX() === 77 && !Object.hasOwn(ro, "x") && !Object.keys(ro).includes("x"), "ReadOnlyComputed: getter works");
            let threw = false;
            try {
                sRo.writeX(88);
            } catch (e) {
                threw = e instanceof TypeError;
            }
            assert(threw, "ReadOnlyComputed: write through base throws TypeError");
            let genericThrew = false;
            try {
                writeGeneric(ro, 88);
            } catch (e) {
                genericThrew = e instanceof TypeError;
            }
            assert(genericThrew, "ReadOnlyComputed: write through generic receiver throws TypeError");

            const wo = new WriteOnlyComputed();
            const sWo: Shape = wo;
            assert(wo.inBase && !Object.hasOwn(wo, "x") && !Object.keys(wo).includes("x"), "WriteOnlyComputed: prototype setter");
            sWo.writeX(91);
            assert(wo.last === 91 && !Object.hasOwn(wo, "x"), "WriteOnlyComputed: setter invoked");

            // Deferred generic receiver shapes (Mapped / IndexedAccess) still invoke accessor.
            assert(readReadonly(c) === 40, "Readonly<T> invokes getter on Computed");
            assert(readNested({ s: c }) === 40, "T['s'] invokes getter on Computed");
            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            mark_class_field_abstract(ast, "Shape", "x");
            rename_class_accessors(
                ast,
                &["Computed", "ReadOnlyComputed", "WriteOnlyComputed"],
                "_x",
                "x",
            );
        }),
        "ok"
    );
}

#[test]
fn abstract_property_works_across_package_boundary() {
    use submilli_engine::compile::{PackageSourceModule, compile_package_checked};
    use submilli_engine::runtime::install_runtime_async;
    use submilli_engine::{EngineFrontEnd, FrontEnd, ModulePath, script_request};

    let dep_source = r#"
        /** Base shape. */
        export class Shape {
            x: number = 0;
            inBase: boolean;
            constructor() {
                this.inBase = "x" in this;
            }
            readX(): number { return this.x; }
            writeX(v: number): void { this.x = v; }
        }

        /** Concrete point. */
        export class ExportedPt extends Shape {
            y: number = 2;
            x: number = 5;
        }

        /**
         * Generic writer over Shape.
         * @param s Target shape.
         * @param v New coordinate.
         */
        export function writeShapeGeneric<T extends Shape>(s: T, v: number): void {
            s.x = v;
        }

        /**
         * Generic optional reader over Shape.
         * @param s Optional shape.
         * @returns Coordinate or undefined.
         */
        export function readShapeGenericOpt<T extends Shape>(s: T | undefined): number | undefined {
            return s?.x;
        }

        /** Wide base with abstract field. */
        export class WideBase {
            v: number | string = 0;
            setV(x: number | string): void { this.v = x; }
            getV(): number | string { return this.v; }
        }

        /** Narrowed abstract intermediate class. */
        export class NarrowMid extends WideBase {
            v: number = 0;
            getNarrow(): number { return this.v; }
        }

        /** Wide optional base with abstract field. */
        export class WideOptBase {
            v?: number | string;
            setV(x: number | string | undefined): void { this.v = x; }
        }

        /** Generic narrowed abstract intermediate class. */
        export class GenMid<T extends number | string> extends WideOptBase {
            v?: T;
            readGen(): T | undefined { return this.v; }
        }

        /** Exported concrete type alias for testing AliasRef NonNull checks. */
        export type Id = string;

        /**
         * Read generic narrowed field through erased type parameter.
         * @param m Target instance.
         * @returns Field value or undefined.
         */
        export function readGenMidErased<U extends number | string>(m: GenMid<U>): U | undefined {
            return m.v;
        }
    "#;

    let (dep_wasm, dep_decl) = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let compiled = compile_package_checked(
                "dep",
                ModulePath::from("lib"),
                &[PackageSourceModule {
                    path: ModulePath::from("lib"),
                    source: dep_source,
                }],
                &[],
            )
            .unwrap();
            let (mut ast, diagnostics) = submilli_engine::compile::typecheck_package_to_typed_ast(
                "dep",
                ModulePath::from("lib"),
                &[PackageSourceModule {
                    path: ModulePath::from("lib"),
                    source: dep_source,
                }],
            );
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            mark_class_field_abstract(&mut ast, "Shape", "x");
            mark_class_field_abstract(&mut ast, "WideBase", "v");
            mark_class_field_abstract(&mut ast, "NarrowMid", "v");
            mark_class_field_abstract(&mut ast, "WideOptBase", "v");
            mark_class_field_abstract(&mut ast, "GenMid", "v");
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let dependencies = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .collect::<Vec<_>>();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                dep_source,
                "lib.ts",
                FileId(0),
                &ast,
                &dependencies,
            )
            .unwrap();
            let mut decl = compiled.declaration;
            for sym in decl
                .types
                .values_mut()
                .chain(decl.runtime_types.values_mut())
            {
                if sym.name == "Shape"
                    && let submilli_engine::TypeKind::Class { fields, .. } = &mut sym.kind
                    && let Some(x) = fields.get_mut("x")
                {
                    x.abstract_property = true;
                }
                if matches!(
                    sym.name.as_str(),
                    "WideBase" | "NarrowMid" | "WideOptBase" | "GenMid"
                ) && let submilli_engine::TypeKind::Class { fields, .. } = &mut sym.kind
                    && let Some(v) = fields.get_mut("v")
                {
                    v.abstract_property = true;
                }
            }
            let json = serde_json::to_string(&decl).unwrap();
            let round_tripped: submilli_engine::PackageDeclaration =
                serde_json::from_str(&json).unwrap();
            (generated.wasm, round_tripped)
        })
        .unwrap()
        .join()
        .unwrap();

    let consumer_source = r#"
        import {
            Id,
            Shape,
            ExportedPt,
            writeShapeGeneric,
            readShapeGenericOpt,
            WideBase,
            NarrowMid,
            WideOptBase,
            GenMid,
            readGenMidErased,
        } from "dep";

        class LocalPt extends Shape {
            y: number = 3;
            x: number = 11;
        }

        class LocalGrandPt extends ExportedPt {}

        class LocalInitInCtor extends Shape {
            y: number = 4;
            beforeWrite: boolean;
            constructor() {
                super();
                this.beforeWrite = "x" in this;
                this.x = 77;
            }
        }

        class LocalComputed extends Shape {
            private v: number = 30;
            get _x(): number { return this.v; }
            set _x(n: number) { this.v = n; }
        }

        class LocalReadOnlyComputed extends Shape {
            get _x(): number { return 66; }
        }

        class NarrowLeaf extends NarrowMid {
            v: number = 1;
        }

        class LocalLazyGenLeaf extends GenMid<number> {}

        class LocalAliasBase {
            id: Id | null = null;
            setId(v: Id | null): void { this.id = v; }
        }

        class LocalAliasMid extends LocalAliasBase {
            id: Id = "";
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: Id = this.id;
                    assert(_v.length >= 0);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
            readId(): Id { return this.id; }
        }

        class LocalAliasLeaf extends LocalAliasMid {
            id: Id = "abc";
        }

        function main(): string {
            const lp = new LocalPt();
            assert(!lp.inBase && lp.readX() === 11 && Object.hasOwn(lp, "x"), "LocalPt");
            lp.writeX(12);
            assert(lp.x === 12, "LocalPt write");

            const gp = new LocalGrandPt();
            assert(!gp.inBase && gp.readX() === 5 && Object.hasOwn(gp, "x"), "LocalGrandPt");

            const ic = new LocalInitInCtor();
            assert(!ic.inBase && !ic.beforeWrite && ic.readX() === 77, "LocalInitInCtor");
            const icKeys = Object.keys(ic);
            assert(icKeys.indexOf("x") > icKeys.indexOf("y"), "LocalInitInCtor key order");
            const ic2 = new LocalInitInCtor();
            assert(ic === ic2, "LocalInitInCtor equal when dynamic abstract field matches");
            const icMap = new Map<LocalInitInCtor, string>();
            icMap.set(ic, "cross-pkg");
            assert(icMap.get(ic2) === "cross-pkg", "LocalInitInCtor hash matches");
            ic2.writeX(88);
            assert(ic !== ic2 && icMap.get(ic2) === undefined, "LocalInitInCtor unequal after dynamic mutation");

            const c = new LocalComputed();
            assert(c.inBase && !Object.hasOwn(c, "x") && c.readX() === 30, "LocalComputed get");
            c.writeX(35);
            assert(c.readX() === 35 && !Object.hasOwn(c, "x"), "LocalComputed set");
            writeShapeGeneric(c, 45);
            assert(readShapeGenericOpt(c) === 45 && !Object.hasOwn(c, "x"), "LocalComputed generic cross-pkg");

            const ro = new LocalReadOnlyComputed();
            assert(readShapeGenericOpt(ro) === 66, "LocalReadOnlyComputed generic read");
            let threw = false;
            try {
                writeShapeGeneric(ro, 99);
            } catch (e) {
                threw = e instanceof TypeError;
            }
            assert(threw, "LocalReadOnlyComputed generic cross-pkg write throws TypeError");

            const nl = new NarrowLeaf();
            const wb: WideBase = nl;
            wb.setV("bad");
            assert(wb.getV() === "bad", "NarrowLeaf: unnarrowed ancestor view returns written value");
            let narrowedThrew = false;
            try {
                nl.getNarrow();
            } catch (e) {
                narrowedThrew = e instanceof TypeError;
            }
            assert(narrowedThrew, "NarrowLeaf: narrowed abstract intermediate enforces TypeError");

            // Cross-package generic narrowed abstract property with post-construction dynamic write.
            const gl = new LocalLazyGenLeaf();
            const glWide: GenMid<number | string> = gl;
            assert(readGenMidErased(glWide) === undefined, "LocalLazyGenLeaf: absent optional ok");
            const glBase: WideOptBase = gl;
            glBase.setV("bad");
            let genCrossThrew = false;
            try {
                readGenMidErased(glWide);
            } catch (e) {
                genCrossThrew = e instanceof TypeError;
            }
            assert(genCrossThrew, "LocalLazyGenLeaf: cross-package erased read enforces concrete guard");

            // Imported concrete `Type::AliasRef` (`Id | null` -> `Id`) must not bypass `NonNull`.
            const al = new LocalAliasLeaf();
            assert(al.absentThrew && al.readId() === "abc", "LocalAliasLeaf: AliasRef NonNull rejects absent undefined");
            const alBase: LocalAliasBase = al;
            alBase.setId(null);
            let aliasNullThrew = false;
            try {
                al.readId();
            } catch (e) {
                aliasNullThrew = e instanceof TypeError;
            }
            assert(aliasNullThrew, "LocalAliasLeaf: AliasRef NonNull rejects null");

            return "ok";
        }
    "#;

    let consumer_wasm = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let stdlib = [&dep_decl];
            let request = script_request(&stdlib);
            let checked = EngineFrontEnd
                .parse_script(consumer_source.to_string(), FileId(0))
                .check(&request)
                .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;
            mark_class_field_abstract(&mut ast, "LocalAliasBase", "id");
            mark_class_field_abstract(&mut ast, "LocalAliasMid", "id");
            // Retain bare `Type::AliasRef` on `LocalAliasMid`'s `id` field/reads
            // to model external declarations that preserve unexpanded alias refs.
            let to_alias_ref = |ty: &Type| match ty {
                Type::Alias {
                    mangled,
                    package,
                    name,
                    args,
                    ..
                } => Some(Type::AliasRef {
                    mangled: mangled.clone(),
                    package: package.clone(),
                    name: name.clone(),
                    args: args.clone(),
                }),
                _ => None,
            };
            let mut rewrote_reads = 0usize;
            for id in ast.expr_ids().unwrap() {
                if let TypedExprKind::FieldAccess { name, .. } = &ast.try_expr(id).unwrap().kind
                    && name.name == "id"
                    && let Some(alias_ref) = to_alias_ref(&ast.try_expr(id).unwrap().ty)
                {
                    ast.try_expr_mut(id).unwrap().ty = alias_ref;
                    rewrote_reads += 1;
                }
            }
            let mut rewrote_target = false;
            for decl in &mut ast.types {
                if let submilli_engine::TypedTypeDecl::Class(class) = decl
                    && class.name.name == "LocalAliasMid"
                {
                    for field in &mut class.fields {
                        if field.name.name == "id"
                            && let Some(check) = &mut field.narrowing_check
                            && let Some(target) = check.minimal_test_target.as_ref()
                            && let Some(alias_ref) = to_alias_ref(target)
                        {
                            check.minimal_test_target = Some(alias_ref);
                            rewrote_target = true;
                        }
                    }
                }
            }
            assert!(
                rewrote_reads > 0 && rewrote_target,
                "expected LocalAliasMid `id` reads and minimal_test_target to rewrite to AliasRef"
            );
            rename_class_accessors(
                &mut ast,
                &["LocalComputed", "LocalReadOnlyComputed"],
                "_x",
                "x",
            );
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let mut dependencies = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .collect::<Vec<_>>();
            dependencies.push(&dep_decl);
            submilli_engine::codegen::codegen_with_type_info(
                consumer_source,
                "consumer.ts",
                FileId(0),
                &ast,
                &dependencies,
            )
            .unwrap()
            .wasm
        })
        .unwrap()
        .join()
        .unwrap();

    let value = pollster::block_on(async move {
        let config = RuntimeConfig::default();
        let engine = config.engine().unwrap();
        let mut store = config
            .store_async(
                &engine,
                submilli_engine::runtime::StoreData::with_vfs(
                    "abstract-prop-pkg".into(),
                    submilli_engine::runtime::Vfs::none(),
                ),
            )
            .unwrap();
        let mut linker = wasmtime::Linker::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let dep_module = wasmtime::Module::new(&engine, &dep_wasm).unwrap();
        let dep_instance = linker
            .instantiate_async(&mut store, &dep_module)
            .await
            .unwrap();
        linker.instance(&mut store, "dep", dep_instance).unwrap();
        let consumer_module = wasmtime::Module::new(&engine, &consumer_wasm).unwrap();
        let consumer_instance = linker
            .instantiate_async(&mut store, &consumer_module)
            .await
            .unwrap();
        submilli_engine::dispatch_main_async(&mut store, &consumer_instance)
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(value, "ok");
}

#[test]
fn abstract_property_narrowing_and_base_ctor_writes() {
    let source = r#"
        class Root {
            value: unknown = 0;
            setValue(v: unknown): void { this.value = v; }
            readValue(): unknown { return this.value; }
        }

        class Child extends Root {
            value: { n: number } = { n: 1 };
        }

        class Base {
            x: number | string = 0;
            setX(v: number | string): void { this.x = v; }
            readBase(): number | string { return this.x; }
        }

        class Mid<T extends number | string> extends Base {
            x: T;
            constructor(init: T) {
                super();
                this.x = init;
            }
            readMid(): T { return this.x; }
        }

        class Leaf extends Mid<number> {
            x: number = 1;
            constructor() { super(1); }
        }

        class InitGenericLeaf extends Mid<number> {
            constructor() { super(1); }
        }

        class CtorReadLeaf extends Mid<number> {
            ctorErasedThrew: boolean = false;
            constructor() {
                super(1);
                const asBase: Base = this;
                asBase.setX("during-ctor");
                const asWide: Mid<number | string> = this;
                try {
                    readMidErased(asWide);
                } catch (e) {
                    this.ctorErasedThrew = e instanceof TypeError;
                }
                this.x = 2;
            }
        }

        class AccessorGenericLeaf extends Mid<number> {
            private stored: number = 7;
            constructor() { super(7); }
            get _x(): number { return this.stored; }
            set _x(v: number) { this.stored = v; }
        }

        class BaseMaybe {
            x: number | string | undefined = undefined;
            setX(v: number | string | undefined): void { this.x = v; }
        }

        class MidOpt<T extends number | string> extends BaseMaybe {
            x?: T;
        }

        class LazyOptLeaf extends MidOpt<number> {}

        class MidStrict<T extends number | string | undefined> extends BaseMaybe {
            x: T;
            constructor(dummy: T) {
                super();
                this.x = dummy;
            }
        }

        class LazyStrictLeaf extends MidStrict<number> {
            constructor() { super(0); }
        }

        function readMidOptErased<U extends number | string>(m: MidOpt<U>): U | undefined {
            return m.x;
        }

        function readMidStrictErased<U extends number | string | undefined>(m: MidStrict<U>): U {
            return m.x;
        }

        function peekStructural<T>(v: { x?: T }): T | undefined {
            return v.x;
        }

        function peekNumber(v: { x?: number }): number | undefined {
            return v.x;
        }

        class PeekBase {
            x: number = 0;
            early: number | undefined;
            earlyNum: number | undefined;
            constructor() {
                this.early = peekStructural<number>(this);
                this.earlyNum = peekNumber(this);
            }
        }

        class NarrowLitMid extends PeekBase {
            x: 1 | 2 = 1;
        }

        class InitLitSub extends NarrowLitMid {
            constructor() {
                super();
                this.x = 1;
            }
        }

        class ConcreteLitSub extends NarrowLitMid {
            x: 1 | 2 = 1;
        }

        class LegacyNoDeclMid extends Base {
            x: number = 0;
            readLegacy(): number { return this.x; }
        }

        class LegacyNoDeclSub extends LegacyNoDeclMid {
            constructor() {
                super();
                this.x = 9;
            }
        }

        class MultiBase {
            a: number | string | boolean = 0;
            b: number | string = 0;
            c: number | string = 0;
            setAll(a: number | string | boolean, b: number | string, c: number | string): void {
                this.a = a;
                this.b = b;
                this.c = c;
            }
        }

        class MultiMid<T extends number | string> extends MultiBase {
            a: T;
            b: T;
            c: T;
            constructor(init: T) {
                super();
                this.a = init;
                this.b = init;
                this.c = init;
            }
            readA(): T { return this.a; }
            readB(): T { return this.b; }
            readC(): T { return this.c; }
        }

        class MultiSub<U extends number> extends MultiMid<number> {
            a: U;
            constructor(init: U) {
                super(init);
                this.a = init;
            }
            readSubA(): U { return this.a; }
        }

        class MultiLeaf extends MultiSub<1 | 2> {
            constructor() { super(1); }
        }

        function readMultiMidA<X extends number | string>(m: MultiMid<X>): X { return m.a; }
        function readMultiMidB<X extends number | string>(m: MultiMid<X>): X { return m.b; }
        function readMultiMidC<X extends number | string>(m: MultiMid<X>): X { return m.c; }
        function readMultiSubA<X extends number>(m: MultiSub<X>): X { return m.a; }

        function readMidKey<U extends number | string>(m: { x: U }, k: "x"): U { return m[k]; }
        function readReadonlyMid<T extends Mid<number>>(r: Readonly<T>): number { return r.x; }
        function deleteField(o: unknown, key: string): boolean { return true; }

        class OptMethodBase {
            f?(): number;
        }

        class OptMethodSub extends OptMethodBase {
            f(): number { return 42; }
        }

        class NarrowFBase {
            f: unknown = 0;
        }

        class NarrowFSub extends NarrowFBase {
            f: number = 1;
        }

        class DeleteOptBase {
            x?: number;
        }

        class DeleteConcreteOptSub extends DeleteOptBase {
            y: number = 1;
            x?: number = 7;
        }

        class DeleteDynamicOptSub extends DeleteOptBase {
            y: number = 1;
            constructor() {
                super();
                this.x = 7;
            }
        }

        class NarrowMid extends Base {
            x: number = 0;
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _early = this.readNarrow();
                    assert(_early === -1);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
            readNarrow(): number { return this.x; }
        }

        class ConcreteNarrowOverAbstract extends NarrowMid {
            x: 1 | 2 = 1;
        }

        class InitLeaf extends NarrowMid {
            constructor() {
                super();
                this.x = 7;
            }
        }

        class WideNum {
            x: number = 0;
            bump(): number { return this.x++; }
        }

        class NarrowNum extends WideNum {
            x: 1 | 2 = 1;
        }

        class BaseWrites {
            opt: number | string | undefined = undefined;
            constructor() {
                this.opt = "from-base";
            }
        }

        class OptResetSub extends BaseWrites {
            opt?: number;
        }

        type RootAlias = Root;

        function readMidErased<U extends number | string>(m: Mid<U>): U {
            return m.x;
        }

        function readMidOpt<U extends number | string>(m: Mid<U> | undefined): U | undefined {
            return m?.x;
        }

        function main(): string {
            // Unnarrowed ancestor view returns written value without enforcing descendant narrowing.
            const child = new Child();
            const asRoot: Root = child;
            const asAlias: RootAlias = child;
            const asReadonly: Readonly<Root> = child;
            asRoot.setValue(42);
            assert(asRoot.readValue() === 42 && asAlias.value === 42 && asReadonly.value === 42, "ancestor view skips child guard");
            let childThrew = false;
            try {
                const _bad = child.value;
                assert(_bad.n === -1);
            } catch (e) {
                childThrew = e instanceof TypeError;
            }
            assert(childThrew, "child view enforces narrowing guard");

            // Generic abstract narrowing guards both concrete subclass slots and dynamic constructor-written slots.
            const leaf = new Leaf();
            const bLeaf: Base = leaf;
            bLeaf.setX("oops");
            assert(bLeaf.readBase() === "oops", "generic base view reads wide value");
            let genericThrew = false;
            try {
                const _bad = leaf.x;
                assert(_bad === -1);
            } catch (e) {
                genericThrew = e instanceof TypeError;
            }
            assert(genericThrew, "generic narrowed leaf enforces guard on concrete slot");

            let readMidThrew = false;
            try {
                const _bad: number = leaf.readMid();
                assert(_bad === -1);
            } catch (e) {
                readMidThrew = e instanceof TypeError;
            }
            assert(readMidThrew, "Mid::readMid enforces generic guard");

            const wideMidLeaf: Mid<number | string> = leaf;
            let erasedThrew = false;
            try {
                readMidErased(wideMidLeaf);
            } catch (e) {
                erasedThrew = e instanceof TypeError;
            }
            assert(erasedThrew, "erased Mid<number | string> read enforces concrete instance guard");

            let optThrew = false;
            try {
                readMidOpt(wideMidLeaf);
            } catch (e) {
                optThrew = e instanceof TypeError;
            }
            assert(optThrew, "erased Mid<number | string> optional chain enforces concrete instance guard");

            const initLeaf = new InitGenericLeaf();
            assert(initLeaf.readMid() === 1 && readMidErased(initLeaf) === 1, "InitGenericLeaf initial read");
            const bInitLeaf: Base = initLeaf;
            bInitLeaf.setX("oops");
            assert(bInitLeaf.readBase() === "oops", "InitGenericLeaf base view reads wide value");
            let initReadMidThrew = false;
            try {
                const _bad: number = initLeaf.readMid();
                assert(_bad === -1);
            } catch (e) {
                initReadMidThrew = e instanceof TypeError;
            }
            assert(initReadMidThrew, "InitGenericLeaf readMid enforces generic guard");

            const wideInitLeaf: Mid<number | string> = initLeaf;
            let initErasedThrew = false;
            try {
                readMidErased(wideInitLeaf);
            } catch (e) {
                initErasedThrew = e instanceof TypeError;
            }
            assert(initErasedThrew, "InitGenericLeaf erased read enforces dynamic instance guard");

            let initOptThrew = false;
            try {
                readMidOpt(wideInitLeaf);
            } catch (e) {
                initOptThrew = e instanceof TypeError;
            }
            assert(initOptThrew, "InitGenericLeaf erased optional chain enforces dynamic instance guard");

            // Erased read during construction still sees guard installed by constructor_argument.
            const ctorRead = new CtorReadLeaf();
            assert(ctorRead.ctorErasedThrew, "CtorReadLeaf: erased read during ctor throws TypeError");

            // Accessor-backed subclass of generic narrowed Mid<T>.
            const accLeaf = new AccessorGenericLeaf();
            const wideAcc: Mid<number | string> = accLeaf;
            assert(accLeaf.readMid() === 7 && readMidErased(wideAcc) === 7, "AccessorGenericLeaf: getter works");

            // Post-construction dynamic write on optional generic narrowed abstract property.
            const lazyOpt = new LazyOptLeaf();
            const wideLazyOpt: MidOpt<number | string> = lazyOpt;
            assert(readMidOptErased(wideLazyOpt) === undefined, "LazyOptLeaf: absent optional returns undefined");
            const lazyOptBase: BaseMaybe = lazyOpt;
            lazyOptBase.setX("late-oops");
            let lazyOptThrew = false;
            try {
                readMidOptErased(wideLazyOpt);
            } catch (e) {
                lazyOptThrew = e instanceof TypeError;
            }
            assert(lazyOptThrew, "LazyOptLeaf: post-construction dynamic write enforced on erased read");

            // Absent read on non-optional generic narrowed abstract property rejects undefined via guard.
            const lazyStrict = new LazyStrictLeaf();
            const wideLazyStrict: MidStrict<number | string | undefined> = lazyStrict;
            let lazyStrictThrew = false;
            try {
                readMidStrictErased(wideLazyStrict);
            } catch (e) {
                lazyStrictThrew = e instanceof TypeError;
            }
            assert(lazyStrictThrew, "LazyStrictLeaf: absent read rejects undefined via concrete guard");

            // Absent optional structural read during base ctor does not trigger descendant narrowing check
            // (both for no-slot constructor writes and for `starts_absent` concrete subclass slots).
            const litSub = new InitLitSub();
            assert(litSub.early === undefined && litSub.earlyNum === undefined && litSub.x === 1, "InitLitSub: absent structural reads skip descendant check");
            const concLitSub = new ConcreteLitSub();
            assert(concLitSub.early === undefined && concLitSub.earlyNum === undefined && concLitSub.x === 1, "ConcreteLitSub: starts_absent structural reads skip descendant check");

            // Narrowed abstract property whose check omits `declaration` still compiles and enforces static check.
            const leg = new LegacyNoDeclSub();
            assert(leg.readLegacy() === 9, "LegacyNoDeclSub: initial read");
            const legBase: Base = leg;
            legBase.setX("bad-legacy");
            let legThrew = false;
            try {
                leg.readLegacy();
            } catch (e) {
                legThrew = e instanceof TypeError;
            }
            assert(legThrew, "LegacyNoDeclSub: static narrowing check throws TypeError");

            // Multi-field (2 abstract + 1 concrete) + multi-level generic narrowing + bind_receiver after grow_fields.
            const ml = new MultiLeaf();
            const mlBase: MultiBase = ml;
            const mlMidWide: MultiMid<number | string> = ml;
            const mlSubWide: MultiSub<number> = ml;
            assert(ml.readA() === 1 && ml.readB() === 1 && ml.readC() === 1 && ml.readSubA() === 1, "MultiLeaf: initial reads");
            // `a = 5` is valid for MultiMid<number> but invalid for MultiSub<1 | 2>.
            mlBase.setAll(5, "bad-b", "bad-c");
            assert(ml.readA() === 5 && readMultiMidA(mlMidWide) === 5, "MultiMid<number> accepts 5 after grow_fields");
            let subAThrew = false;
            try {
                readMultiSubA(mlSubWide);
            } catch (e) {
                subAThrew = e instanceof TypeError;
            }
            assert(subAThrew, "MultiSub<1 | 2> rejects 5 via its own context-row guard");
            let midBThrew = false;
            try {
                readMultiMidB(mlMidWide);
            } catch (e) {
                midBThrew = e instanceof TypeError;
            }
            assert(midBThrew, "MultiMid second abstract guard (b) rejects string");
            let midCThrew = false;
            try {
                readMultiMidC(mlMidWide);
            } catch (e) {
                midCThrew = e instanceof TypeError;
            }
            assert(midCThrew, "MultiMid concrete guard (c) rejects string");
            let bindRecvThrew = false;
            try {
                ml.readB();
            } catch (e) {
                bindRecvThrew = e instanceof TypeError;
            }
            assert(bindRecvThrew, "MultiMid::readB bind_receiver still works after grow_fields");

            // Narrowed abstract intermediate enforces guard on constructor-written subclass,
            // including catching absent reads during base construction as TypeError (not Wasm trap).
            const il = new InitLeaf();
            assert(il.absentThrew, "NarrowMid reading absent abstract property throws catchable TypeError");
            const bIl: Base = il;
            bIl.setX("nope");
            assert(bIl.readBase() === "nope", "InitLeaf base view reads wide value");
            let midThrew = false;
            try {
                il.readNarrow();
            } catch (e) {
                midThrew = e instanceof TypeError;
            }
            assert(midThrew, "InitLeaf narrowed abstract view throws TypeError");

            // Postfix unary on an unnarrowed abstract base does not spuriously enforce descendant narrowing.
            const wn: WideNum = new NarrowNum();
            wn.x = 5;
            assert(wn.bump() === 5 && wn.x === 6, "postfix on unnarrowed abstract base skips descendant check");

            // Uninitialized optional concrete field over abstract property resets base ctor write.
            const sub = new OptResetSub();
            assert(sub.opt === undefined && "opt" in sub && Object.hasOwn(sub, "opt"), "OptResetSub resets base write");

            // Dynamic bracket reads, Readonly<T> dynamic reads, and Record casts enforce abstract guards.
            let bracketLeafThrew = false;
            try {
                readMidKey<number | string>(wideMidLeaf, "x");
            } catch (e) {
                bracketLeafThrew = e instanceof TypeError;
            }
            assert(bracketLeafThrew, "Leaf: dynamic m[k] enforces abstract guard");

            let readonlyLeafThrew = false;
            try {
                readReadonlyMid(leaf);
            } catch (e) {
                readonlyLeafThrew = e instanceof TypeError;
            }
            assert(readonlyLeafThrew, "Leaf: Readonly<T>.x throws catchable TypeError (not trap)");

            let recordLeafThrew = false;
            try {
                const _r = (leaf as unknown) as Record<string, unknown>;
                assert(_r["x"] === -1);
            } catch (e) {
                recordLeafThrew = e instanceof TypeError;
            }
            assert(recordLeafThrew, "Leaf: Record cast enforces abstract guard");

            let bracketInitThrew = false;
            try {
                readMidKey<number | string>(wideInitLeaf, "x");
            } catch (e) {
                bracketInitThrew = e instanceof TypeError;
            }
            assert(bracketInitThrew, "InitGenericLeaf: dynamic m[k] enforces abstract guard");

            let recordInitThrew = false;
            try {
                const _r = (initLeaf as unknown) as Record<string, unknown>;
                assert(_r["x"] === -1);
            } catch (e) {
                recordInitThrew = e instanceof TypeError;
            }
            assert(recordInitThrew, "InitGenericLeaf: Record cast enforces abstract guard");

            // Concrete subclass further narrowing an already-narrowed abstract ancestor field.
            const cna = new ConcreteNarrowOverAbstract();
            const cnaBase: Base = cna;
            const cnaMid: NarrowMid = cna;
            cnaBase.setX(5);
            assert(cnaMid.readNarrow() === 5, "ConcreteNarrowOverAbstract: NarrowMid accepts 5");
            let cnaLeafThrew = false;
            try {
                const _bad = cna.x;
                assert(_bad === 1);
            } catch (e) {
                cnaLeafThrew = e instanceof TypeError;
            }
            assert(cnaLeafThrew, "ConcreteNarrowOverAbstract: concrete slot guard rejects 5");
            cnaBase.setX("bad");
            let cnaMidThrew = false;
            try {
                cnaMid.readNarrow();
            } catch (e) {
                cnaMidThrew = e instanceof TypeError;
            }
            assert(cnaMidThrew, "ConcreteNarrowOverAbstract: abstract context guard rejects string");

            // Optional method override on an unrelated class still reads closure when another class narrows `f`.
            const _nf = new NarrowFSub();
            assert(_nf.f === 1);
            const optMethodView: { f?: () => number } = new OptMethodSub();
            assert(optMethodView.f !== undefined && optMethodView.f() === 42, "OptMethodSub: structural read preserves optional method override");

            // Deleting an optional abstract property (concrete starts_absent slot & dynamic slot) restores absent state.
            const dConc = new DeleteConcreteOptSub();
            const dConc2 = new DeleteConcreteOptSub();
            assert("x" in dConc && Object.hasOwn(dConc, "x") && Object.keys(dConc).includes("x"), "DeleteConcreteOptSub: present before delete");
            deleteField(dConc, "x");
            deleteField(dConc2, "x");
            assert(!("x" in dConc) && !Object.hasOwn(dConc, "x") && !Object.keys(dConc).includes("x"), "DeleteConcreteOptSub: absent after delete");
            const dConcView: { x?: number } = dConc;
            assert(dConcView.x === undefined && dConc === dConc2, "DeleteConcreteOptSub: structural read & equals after delete");
            const dConcMap = new Map<DeleteConcreteOptSub, string>();
            dConcMap.set(dConc, "del");
            assert(dConcMap.get(dConc2) === "del", "DeleteConcreteOptSub: Map hash after delete");

            const dDyn = new DeleteDynamicOptSub();
            const dDyn2 = new DeleteDynamicOptSub();
            assert("x" in dDyn && Object.hasOwn(dDyn, "x") && Object.keys(dDyn).includes("x"), "DeleteDynamicOptSub: present before delete");
            deleteField(dDyn, "x");
            deleteField(dDyn2, "x");
            assert(!("x" in dDyn) && !Object.hasOwn(dDyn, "x") && !Object.keys(dDyn).includes("x"), "DeleteDynamicOptSub: absent after delete");
            const dDynView: { x?: number } = dDyn;
            assert(dDynView.x === undefined && dDyn === dDyn2, "DeleteDynamicOptSub: structural read & equals after delete");
            const dDynMap = new Map<DeleteDynamicOptSub, string>();
            dDynMap.set(dDyn, "del");
            assert(dDynMap.get(dDyn2) === "del", "DeleteDynamicOptSub: Map hash after delete");

            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            mark_class_field_abstract(ast, "Root", "value");
            mark_class_field_abstract(ast, "Base", "x");
            mark_class_field_abstract(ast, "Mid", "x");
            mark_class_field_abstract(ast, "BaseMaybe", "x");
            mark_class_field_abstract(ast, "MidOpt", "x");
            mark_class_field_abstract(ast, "MidStrict", "x");
            // Remove MidStrict's placeholder `this.x = dummy;` so LazyStrictLeaf leaves x absent.
            let mid_strict_body = ast.types.iter().find_map(|decl| {
                if let submilli_engine::TypedTypeDecl::Class(class) = decl
                    && class.name.name == "MidStrict"
                {
                    class.constructor.as_ref().map(|ctor| ctor.body)
                } else {
                    None
                }
            });
            if let Some(body) = mid_strict_body
                && let submilli_engine::TypedStmtKind::Block(stmts) =
                    &mut ast.try_stmt_mut(body).unwrap().kind
            {
                stmts.truncate(1);
            }
            mark_class_field_abstract(ast, "PeekBase", "x");
            mark_class_field_abstract(ast, "NarrowLitMid", "x");
            mark_class_field_abstract(ast, "LegacyNoDeclMid", "x");
            // Simulate a deserialized or external front-end check omitting `declaration`.
            let mut legacy_mangled = None;
            for decl in &mut ast.types {
                if let submilli_engine::TypedTypeDecl::Class(class) = decl
                    && class.name.name == "LegacyNoDeclMid"
                {
                    for field in &mut class.fields {
                        if field.name.name == "x"
                            && let Some(check) = &mut field.narrowing_check
                        {
                            legacy_mangled = check.declaration.take();
                        }
                    }
                }
            }
            if let Some(mangled) = legacy_mangled {
                for guards in ast.runtime_field_guards.values_mut() {
                    guards.retain(|guard| guard.check.declaration.as_ref() != Some(&mangled));
                }
            }
            mark_class_field_abstract(ast, "MultiBase", "a");
            mark_class_field_abstract(ast, "MultiBase", "b");
            mark_class_field_abstract(ast, "MultiMid", "a");
            mark_class_field_abstract(ast, "MultiMid", "b");
            mark_class_field_abstract(ast, "MultiSub", "a");
            mark_class_field_abstract(ast, "NarrowMid", "x");
            mark_class_field_abstract(ast, "WideNum", "x");
            mark_class_field_abstract(ast, "BaseWrites", "opt");
            mark_class_field_abstract(ast, "NarrowFBase", "f");
            mark_class_field_abstract(ast, "DeleteOptBase", "x");
            rename_class_accessors(ast, &["AccessorGenericLeaf"], "_x", "x");
            let mut deleted = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                if mangled != submilli_engine::mangle::package_symbol("main", "deleteField") {
                    continue;
                }
                let TypedExprKind::String(name) = &ast.try_expr(args[1]).unwrap().kind else {
                    panic!("literal key");
                };
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::DeleteField {
                    receiver: args[0],
                    name: Ident {
                        name: name.clone(),
                        span: expr.span,
                    },
                };
                deleted += 1;
            }
            assert_eq!(deleted, 4);
        }),
        "ok"
    );
}

#[test]
fn abstract_property_methods_errors_and_operators() {
    let source = r#"
        class CallableBase {
            fn: () => number = () => 0;
            inBase: boolean;
            ownInBase: boolean;
            constructor() {
                this.inBase = "fn" in this;
                this.ownInBase = Object.hasOwn(this, "fn");
            }
            invoke(): number { return this.fn(); }
        }

        class MethodSub extends CallableBase {
            tag: number = 1;
            _fn(): number { return 42 + this.tag; }
        }

        class AbstractToStringBase {
            toString: () => string = () => "";
        }

        class CustomToStringSub extends AbstractToStringBase {
            label: string = "custom";
            _toString(): string { return "str:" + this.label; }
        }

        class DynToStringSub extends AbstractToStringBase {
            label: string = "dyn";
            constructor() {
                super();
                this.toString = () => "dyn:" + this.label;
            }
        }

        class AbstractErrBase extends Error {
            code: number = 0;
            inBase: boolean;
            constructor(msg: string) {
                super(msg);
                this.inBase = "code" in this;
            }
            readCode(): number { return this.code; }
        }

        class ConcreteErrSub extends AbstractErrBase {
            code: number = 503;
        }

        class OpsBase {
            x: number | undefined = 0;
            fillDefault(d: number): void { this.x = this.x ?? d; }
        }

        class OpsNumBase {
            n: number = 0;
            addToN(d: number): void { this.n += d; }
        }

        class OpsSub extends OpsBase {
            y: number = 10;
            constructor() {
                super();
                this.fillDefault(5);
            }
        }

        class OpsNumSub extends OpsNumBase {
            y: number = 2;
            constructor() {
                super();
                this.n = 7;
            }
        }

        function main(): string {
            // Subclass method implementing abstract property.
            const m1 = new MethodSub();
            const m2 = new MethodSub();
            assert(m1.inBase && !m1.ownInBase, "MethodSub: prototype method visible via in, not own");
            assert("fn" in m1 && !Object.hasOwn(m1, "fn"), "MethodSub: after ctor still prototype method");
            assert(!Object.keys(m1).includes("fn"), "MethodSub: Object.keys omits method");
            assert(m1.invoke() === 43, "MethodSub: invoke through base");
            assert(m1 === m2, "MethodSub: equal instances");
            const mMap = new Map<MethodSub, string>();
            mMap.set(m1, "ok");
            assert(mMap.get(m2) === "ok", "MethodSub: Map hash matches");

            // Abstract toString implemented by subclass method or dynamic constructor assignment.
            const ts = new CustomToStringSub();
            const tsBase: AbstractToStringBase = ts;
            assert(tsBase.toString() === "str:custom", "CustomToStringSub: toString through base");
            assert(String(ts) === "str:custom" && `${ts}` === "str:custom", "CustomToStringSub: String()/template coercion");
            const dynTs = new DynToStringSub();
            assert(String(dynTs) === "dyn:dyn" && `${dynTs}` === "dyn:dyn", "DynToStringSub: dynamic toString coercion");

            // Error subclass with abstract property preserves RefEq and identity hashing.
            const e1 = new ConcreteErrSub("boom");
            const e2 = new ConcreteErrSub("boom");
            assert(!e1.inBase && e1.readCode() === 503 && Object.hasOwn(e1, "code"), "ConcreteErrSub: absent in base, present after init");
            assert(e1 === e1 && e1 !== e2, "ConcreteErrSub: Error uses RefEq");
            const eMap = new Map<ConcreteErrSub, number>();
            eMap.set(e1, 1);
            assert(eMap.get(e1) === 1 && eMap.get(e2) === undefined, "ConcreteErrSub: Error identity hash");

            // Compound assignment, nullish fallback, destructuring, for..in, entries/values.
            const ops = new OpsSub();
            assert(ops.x === 5 && Object.hasOwn(ops, "x"), "OpsSub: ?? defines dynamic field");
            ops.fillDefault(99);
            assert(ops.x === 5, "OpsSub: ?? keeps existing value");
            const { x } = ops;
            assert(x === 5, "OpsSub: destructuring reads dynamic abstract field");

            const on = new OpsNumSub();
            on.addToN(3);
            assert(on.n === 10, "OpsNumSub: += updates dynamic abstract field");
            const forInKeys: string[] = [];
            for (const k in on) {
                forInKeys.push(k);
            }
            assert(forInKeys.join(",") === "y,n", "OpsNumSub: for..in enumerates y then dynamic n");
            assert(Object.entries(on).length === 2, "OpsNumSub: Object.entries length");
            assert(Object.values(on).length === 2, "OpsNumSub: Object.values length");

            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            mark_class_field_abstract(ast, "CallableBase", "fn");
            rename_class_method(ast, "MethodSub", "_fn", "fn");
            mark_class_field_abstract(ast, "AbstractToStringBase", "toString");
            rename_class_method(ast, "CustomToStringSub", "_toString", "toString");
            mark_class_field_abstract(ast, "AbstractErrBase", "code");
            mark_class_field_abstract(ast, "OpsBase", "x");
            mark_class_field_abstract(ast, "OpsNumBase", "n");
        }),
        "ok"
    );
}

#[test]
fn abstract_property_absent_reads_without_getters() {
    // Module declares NO getter accessors, verifying absent/reset/setter-only
    // abstract reads, `NonNull`-narrowed abstract properties (with and without
    // generic instance guards), and narrowed `++` never trap: unnarrowed reads
    // yield `undefined`, unnarrowed `++` yields `NaN` (matching JS), and
    // narrowed reads / `++` throw a catchable `TypeError`.
    let source = r#"
        class PrimBase {
            x: number = 0;
            readInBase: unknown = 1;
            bumpInBase: number = 0;
            constructor() {
                this.readInBase = this.x;
                this.bumpInBase = this.x++;
            }
            bump(): number { return this.x++; }
        }

        class PrimSub extends PrimBase {
            x: number = 1;
        }

        class ResetSub extends PrimBase {
            x: number;
            bumpAfterReset: number = 0;
            constructor() {
                super();
                this.bumpAfterReset = this.bump();
                this.x = 5;
            }
        }

        class NarrowBase {
            v: number | string = 0;
        }

        class NarrowMid extends NarrowBase {
            v: number = 0;
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: number = this.v;
                    assert(_v === -1);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
        }

        class NarrowSub extends NarrowMid {
            v: number = 3;
        }

        class NullBase {
            n: number | null = null;
            setN(v: number | null): void { this.n = v; }
        }

        class NullMid extends NullBase {
            n: number = 0;
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: number = this.n;
                    assert(_v === -1);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
            readN(): number { return this.n; }
            bumpN(): number { return this.n++; }
        }

        class NullConcreteSub extends NullMid {
            n: number = 4;
            bumpOwn(): number { return this.n++; }
        }

        class NullResetSub extends NullMid {
            n: number;
            readAfterResetThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: number = this.readN();
                    assert(_v === -1);
                } catch (e) {
                    this.readAfterResetThrew = e instanceof TypeError;
                }
                this.n = 7;
            }
        }

        class GenNullBase<T> {
            n: T | null = null;
            setN(v: T | null): void { this.n = v; }
        }

        class GenNullMid<T> extends GenNullBase<T> {
            n: T;
            absentThrew: boolean = false;
            constructor(init: T) {
                super();
                try {
                    const _v: T = this.readN();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.n = init;
            }
            readN(): T { return this.n; }
        }

        class GenNullResetSub extends GenNullMid<number> {
            n: number;
            bracketAfterResetThrew: boolean = false;
            recordCastAfterResetThrew: boolean = false;
            constructor() {
                super(0);
                try {
                    const view: { n: unknown } = this;
                    const key: "n" = "n";
                    const _v = view[key];
                    assert(_v === 0);
                } catch (e) {
                    this.bracketAfterResetThrew = e instanceof TypeError;
                }
                try {
                    const _rec = (this as unknown) as Record<string, unknown>;
                    assert(_rec["n"] === 0);
                } catch (e) {
                    this.recordCastAfterResetThrew = e instanceof TypeError;
                }
                this.n = 11;
            }
        }

        class GenNullableSub extends GenNullMid<number | null> {
            n: number | null = null;
        }

        class GenNullableObjSub extends GenNullMid<object | null> {
            n: object | null = null;
        }

        class GenOptUndefSub extends GenNullMid<number | undefined> {
            n: number | undefined;
        }

        class OptNullBase {
            n?: number | null = null;
            setN(v: number | null | undefined): void { this.n = v; }
        }

        class OptNullMid extends OptNullBase {
            n?: number;
            absentValue: number | undefined = 1;
            constructor() {
                super();
                this.absentValue = this.n;
            }
            readN(): number | undefined { return this.n; }
        }

        class OptNullSub extends OptNullMid {
            n?: number = 8;
        }

        class EmptyObjBase {
            v: {} | null = null;
            setV(v: {} | null): void { this.v = v; }
        }

        class EmptyObjMid extends EmptyObjBase {
            v: {} = 0;
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: {} = this.v;
                    assert(_v === 0);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
            readV(): {} { return this.v; }
        }

        class EmptyObjSub extends EmptyObjMid {
            v: {} = 1;
        }

        class NonPrimBase {
            v: object | null = null;
            setV(v: object | null): void { this.v = v; }
        }

        class NonPrimMid extends NonPrimBase {
            v: object = {};
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: object = this.v;
                    assert(_v !== null);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
            readV(): object { return this.v; }
        }

        class NonPrimSub extends NonPrimMid {
            v: object = { ok: true };
        }

        type RecNode = { next: RecNode | null };
        type RecNext = NonNullable<RecNode["next"]>;

        class RecAliasBase {
            node: RecNext | null = null;
            setNode(v: RecNext | null): void { this.node = v; }
        }

        class RecAliasMid extends RecAliasBase {
            node: RecNext = { next: null };
            absentThrew: boolean = false;
            constructor() {
                super();
                try {
                    const _v: RecNext = this.node;
                    assert(_v !== null);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
            }
            readNode(): RecNext { return this.node; }
        }

        class RecAliasSub extends RecAliasMid {
            node: RecNext = { next: null };
        }

        type Wrap<T> = T | { nested: Wrap<Wrap<T>> };
        type InnerWrap = NonNullable<Wrap<undefined>>["nested"];

        class WrapAliasBase {
            w: InnerWrap | null = null;
            setW(v: InnerWrap | null): void { this.w = v; }
        }

        class WrapAliasMid extends WrapAliasBase {
            w: InnerWrap = undefined;
            absentValue: InnerWrap = undefined;
            constructor() {
                super();
                this.absentValue = this.w;
            }
            readW(): InnerWrap { return this.w; }
        }

        class WrapAliasSub extends WrapAliasMid {
            w: InnerWrap = undefined;
        }

        class NonNullUtilBase<T> {
            v: NonNullable<T> | null = null;
            setV(x: NonNullable<T> | null): void { this.v = x; }
        }

        class NonNullUtilMid<T> extends NonNullUtilBase<T> {
            v: NonNullable<T>;
            absentThrew: boolean = false;
            constructor(init: NonNullable<T>) {
                super();
                try {
                    const _v: NonNullable<T> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): NonNullable<T> { return this.v; }
        }

        class NonNullUtilSub extends NonNullUtilMid<number | null> {
            v: number = 9;
        }

        class PickUtilBase<T extends { a: number; b: string }> {
            v: Pick<T, "a"> | null = null;
            setV(x: Pick<T, "a"> | null): void { this.v = x; }
        }

        class PickUtilMid<T extends { a: number; b: string }> extends PickUtilBase<T> {
            v: Pick<T, "a">;
            absentThrew: boolean = false;
            constructor(init: Pick<T, "a">) {
                super();
                try {
                    const _v: Pick<T, "a"> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Pick<T, "a"> { return this.v; }
        }

        class PickUtilSub extends PickUtilMid<{ a: number; b: string }> {
            v: { a: number } = { a: 4 };
        }

        class PickUnionBase<T extends { a: number; b: string }> {
            v: Pick<T, "a"> | number | null = null;
            setV(x: Pick<T, "a"> | number | null): void { this.v = x; }
        }

        class PickUnionMid<T extends { a: number; b: string }> extends PickUnionBase<T> {
            v: Pick<T, "a"> | number;
            absentThrew: boolean = false;
            constructor(init: Pick<T, "a"> | number) {
                super();
                try {
                    const _v: Pick<T, "a"> | number = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Pick<T, "a"> | number { return this.v; }
        }

        class PickUnionSub extends PickUnionMid<{ a: number; b: string }> {
            v: { a: number } | number = 7;
        }

        class PartialUtilBase<T> {
            v: Partial<T> | null = null;
            setV(x: Partial<T> | null): void { this.v = x; }
        }

        class PartialUtilMid<T> extends PartialUtilBase<T> {
            v: Partial<T>;
            absentThrew: boolean = false;
            constructor(init: Partial<T>) {
                super();
                try {
                    const _v: Partial<T> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Partial<T> { return this.v; }
        }

        class PartialUnknownSub extends PartialUtilMid<unknown> {
            v: {} = { ok: true };
        }

        class KeyBase<T> {
            k: keyof T | null = null;
            setK(x: keyof T | null): void { this.k = x; }
        }

        class KeyMid<T> extends KeyBase<T> {
            k: keyof T;
            absentThrew: boolean = false;
            constructor(init: keyof T) {
                super();
                try {
                    const _k: keyof T = this.readK();
                    assert(_k === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.k = init;
            }
            readK(): keyof T { return this.k; }
        }

        class KeySub extends KeyMid<{ a: number; b: string }> {
            k: "a" | "b" = "a";
        }

        class RetUtilBase<F extends () => unknown> {
            v: ReturnType<F> | null = null;
            setV(x: ReturnType<F> | null): void { this.v = x; }
        }

        class RetUtilMid<F extends () => unknown> extends RetUtilBase<F> {
            v: ReturnType<F>;
            absentThrew: boolean = false;
            constructor(init: ReturnType<F>) {
                super();
                try {
                    const _v: ReturnType<F> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): ReturnType<F> { return this.v; }
        }

        class RetNumSub extends RetUtilMid<() => number> {
            v: number = 12;
        }

        class RetVoidSub extends RetUtilMid<() => void> {
            v: void = undefined;
        }

        class RetNullableSub extends RetUtilMid<() => number | null> {
            v: number | null = null;
        }

        class ExclUtilBase<T> {
            v: Exclude<T, null | undefined> | null = null;
            setV(x: Exclude<T, null | undefined> | null): void { this.v = x; }
        }

        class ExclUtilMid<T> extends ExclUtilBase<T> {
            v: Exclude<T, null | undefined>;
            absentThrew: boolean = false;
            constructor(init: Exclude<T, null | undefined>) {
                super();
                try {
                    const _v: Exclude<T, null | undefined> = this.readV();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Exclude<T, null | undefined> { return this.v; }
        }

        class ExclNumSub extends ExclUtilMid<number | null | undefined> {
            v: number = 13;
        }

        class ExclUnknownSub extends ExclUtilMid<unknown> {}

        class ExclVoidSub extends ExclUtilMid<void> {
            v: void = undefined;
        }

        class ExtrUtilBase<T> {
            v: Extract<T, number> | null = null;
            setV(x: Extract<T, number> | null): void { this.v = x; }
        }

        class ExtrUtilMid<T> extends ExtrUtilBase<T> {
            v: Extract<T, number>;
            absentThrew: boolean = false;
            constructor(init: Extract<T, number>) {
                super();
                try {
                    const _v: Extract<T, number> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Extract<T, number> { return this.v; }
        }

        class ExtrNumSub extends ExtrUtilMid<number | null> {
            v: number = 14;
        }

        class FlatUtilBase<A> {
            v: FlatArray<A, 1> | null = null;
            setV(x: FlatArray<A, 1> | null): void { this.v = x; }
        }

        class FlatUtilMid<A> extends FlatUtilBase<A> {
            v: FlatArray<A, 1>;
            absentThrew: boolean = false;
            constructor(init: FlatArray<A, 1>) {
                super();
                try {
                    const _v: FlatArray<A, 1> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): FlatArray<A, 1> { return this.v; }
        }

        class FlatNumSub extends FlatUtilMid<number[][]> {
            v: number = 15;
        }

        class FlatZeroBase<A> {
            v: FlatArray<A, 0> | null = null;
            setV(x: FlatArray<A, 0> | null): void { this.v = x; }
        }

        class FlatZeroMid<A> extends FlatZeroBase<A> {
            v: FlatArray<A, 0>;
            absentThrew: boolean = false;
            constructor(init: FlatArray<A, 0>) {
                super();
                try {
                    const _v: FlatArray<A, 0> = this.readV();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): FlatArray<A, 0> { return this.v; }
        }

        class FlatZeroSub extends FlatZeroMid<(number | null)[][]> {
            v: (number | null)[] = [1];
        }

        class FlatOptTupleSub extends FlatZeroMid<[number, string?]> {
            v: number | string | undefined = undefined;
        }

        type RecPick<T extends { a: number; b: string }> = Pick<T, "a"> | { next: RecPick<T> };

        class RecPickBase<T extends { a: number; b: string }> {
            v: RecPick<T> | null = null;
            setV(x: RecPick<T> | null): void { this.v = x; }
        }

        class RecPickMid<T extends { a: number; b: string }> extends RecPickBase<T> {
            v: RecPick<T>;
            absentThrew: boolean = false;
            constructor(init: RecPick<T>) {
                super();
                try {
                    const _v: RecPick<T> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): RecPick<T> { return this.v; }
        }

        class RecPickSub extends RecPickMid<{ a: number; b: string }> {
            v: RecPick<{ a: number; b: string }> = { a: 8 };
        }

        // Composed utilities + parameterized factory guard (`field_guards::body`).
        class NestedExclBase<T> {
            v: Exclude<Exclude<T, undefined>, null> | null = null;
            setV(x: Exclude<Exclude<T, undefined>, null> | null): void { this.v = x; }
        }

        class NestedExclMid<T> extends NestedExclBase<T> {
            v: Exclude<Exclude<T, undefined>, null>;
            absentThrew: boolean = false;
            constructor(init: Exclude<Exclude<T, undefined>, null>) {
                super();
                try {
                    const _v: Exclude<Exclude<T, undefined>, null> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Exclude<Exclude<T, undefined>, null> { return this.v; }
        }

        class NestedExclSub extends NestedExclMid<number | null | undefined> {
            v: number = 16;
        }

        class PartialRetBase<F extends () => unknown> {
            v: Partial<ReturnType<F>> | null = null;
            setV(x: Partial<ReturnType<F>> | null): void { this.v = x; }
        }

        class PartialRetMid<F extends () => unknown> extends PartialRetBase<F> {
            v: Partial<ReturnType<F>>;
            absentThrew: boolean = false;
            constructor(init: Partial<ReturnType<F>>) {
                super();
                try {
                    const _v: Partial<ReturnType<F>> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Partial<ReturnType<F>> { return this.v; }
        }

        class PartialRetUnknownSub extends PartialRetMid<() => unknown> {
            v: {} = { ok: true };
        }

        class FlatNegOneBase<A> {
            v: FlatArray<A, -1> | null = null;
            setV(x: FlatArray<A, -1> | null): void { this.v = x; }
        }

        class FlatNegOneMid<A> extends FlatNegOneBase<A> {
            v: FlatArray<A, -1>;
            absentThrew: boolean = false;
            constructor(init: FlatArray<A, -1>) {
                super();
                try {
                    const _v: FlatArray<A, -1> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): FlatArray<A, -1> { return this.v; }
        }

        class FlatNegOneSub extends FlatNegOneMid<null[]> {
            v: null[] = [null];
        }

        class GenNonNullWrap<U> extends GenNullMid<NonNullable<U>> {}

        function makeGenNonNullWrap<U>(init: NonNullable<U>): GenNonNullWrap<U> {
            return new GenNonNullWrap<U>(init);
        }

        class BigIntNullBase {
            b: bigint | null = null;
            setB(v: bigint | null): void { this.b = v; }
        }

        class BigIntNullMid extends BigIntNullBase {
            b: bigint = 0n;
            bumpB(): bigint { return this.b++; }
        }

        class BigIntNullSub extends BigIntNullMid {
            b: bigint = 2n;
            bumpOwn(): bigint { return this.b++; }
        }

        class NullWriteOnlySub extends NullMid {
            last: number = 0;
            set _n(v: number) { this.last = v; }
        }

        class WriteOnlyBase {
            w: number = 0;
            readW(): number { return this.w; }
            bumpW(): number { return this.w++; }
        }

        class WriteOnlySub extends WriteOnlyBase {
            last: number = 0;
            set _w(v: number) { this.last = v; }
        }

        function assertThrowsTypeError(fn: () => void, msg: string): void {
            let threw = false;
            try {
                fn();
            } catch (e) {
                threw = e instanceof TypeError;
            }
            assert(threw, msg);
        }

        function main(): string {
            const p = new PrimSub();
            assert(
                p.readInBase === undefined && Number.isNaN(p.bumpInBase) && p.x === 1,
                "PrimSub: absent read yields undefined, absent ++ yields NaN before subclass init"
            );

            const r = new ResetSub();
            assert(
                r.readInBase === undefined
                    && Number.isNaN(r.bumpInBase)
                    && Number.isNaN(r.bumpAfterReset)
                    && r.x === 5,
                "ResetSub: ++ after FieldSetup::Reset yields NaN without trapping"
            );

            const n = new NarrowSub();
            assert(n.absentThrew && n.v === 3, "NarrowSub: narrowed absent read throws TypeError");

            // FieldNarrowingTest::NonNull must reject absent/reset `$Undefined`
            // (both unguarded and with generic instance guards) and `null` on `++`.
            const nc = new NullConcreteSub();
            assert(nc.absentThrew && nc.readN() === 4, "NullConcreteSub: NonNull rejects absent undefined");
            const nb: NullBase = nc;
            nb.setN(null);
            assertThrowsTypeError(
                () => { nc.bumpN(); },
                "NullConcreteSub: abstract ++ on NonNull-narrowed null throws TypeError"
            );
            assertThrowsTypeError(
                () => { nc.bumpOwn(); },
                "NullConcreteSub: direct ++ on NonNull-narrowed null throws TypeError"
            );

            const nr = new NullResetSub();
            assert(
                nr.absentThrew && nr.readAfterResetThrew && nr.readN() === 7,
                "NullResetSub: NonNull rejects absent and FieldSetup::Reset undefined"
            );

            const gnr = new GenNullResetSub();
            assert(
                gnr.absentThrew
                    && gnr.bracketAfterResetThrew
                    && gnr.recordCastAfterResetThrew
                    && gnr.readN() === 11,
                "GenNullResetSub: guarded NonNull rejects absent undefined, m[k], and Record cast after FieldSetup::Reset"
            );

            // `number | null` (structural guard) and `object | null` (NonNull (true, false)):
            // accept `null`, reject absent `$Undefined`.
            const gns = new GenNullableSub(null);
            assert(
                gns.absentThrew && gns.readN() === null,
                "GenNullableSub: accepts null and rejects absent undefined"
            );
            const gnos = new GenNullableObjSub(null);
            assert(
                gnos.absentThrew && gnos.readN() === null,
                "GenNullableObjSub: NonNull (true, false) accepts null and rejects absent undefined"
            );

            // (false, true): `number | undefined` accepts absent/reset `undefined`, rejects `null`.
            const gou = new GenOptUndefSub(undefined);
            assert(
                !gou.absentThrew && gou.readN() === undefined,
                "GenOptUndefSub: accepts absent/reset undefined"
            );
            const gouBase: GenNullBase<number | undefined> = gou;
            gouBase.setN(null);
            assertThrowsTypeError(
                () => { gou.readN(); },
                "GenOptUndefSub: rejects null"
            );

            const ons = new OptNullSub();
            assert(
                ons.absentValue === undefined && ons.readN() === 8,
                "OptNullSub: optional NonNull (false, true) accepts absent undefined"
            );
            const onsBase: OptNullBase = ons;
            onsBase.setN(null);
            assertThrowsTypeError(
                () => { ons.readN(); },
                "OptNullSub: optional NonNull (false, true) rejects null"
            );

            // (false, false) on `{}` and `object`: reject both `null` and `$Undefined`.
            const eos = new EmptyObjSub();
            assert(eos.absentThrew && eos.readV() === 1, "EmptyObjSub: {} rejects absent undefined");
            const eosBase: EmptyObjBase = eos;
            eosBase.setV(null);
            assertThrowsTypeError(
                () => { eos.readV(); },
                "EmptyObjSub: {} rejects null"
            );

            const nps = new NonPrimSub();
            assert(nps.absentThrew, "NonPrimSub: object rejects absent undefined");
            const npsBase: NonPrimBase = nps;
            npsBase.setV(null);
            assertThrowsTypeError(
                () => { nps.readV(); },
                "NonPrimSub: object rejects null"
            );

            // Genuine `Type::AliasRef` cases: recursive back-edge, nested generic
            // recursive alias (`Wrap<Wrap<undefined>>`), and deferred utilities.
            const ras = new RecAliasSub();
            const rasNode: RecNode = ras.readNode();
            assert(ras.absentThrew && rasNode.next === null, "RecAliasSub: recursive AliasRef rejects absent undefined");
            const rasBase: RecAliasBase = ras;
            rasBase.setNode(null);
            assertThrowsTypeError(
                () => { ras.readNode(); },
                "RecAliasSub: recursive AliasRef rejects null"
            );

            const was = new WrapAliasSub();
            assert(
                was.absentValue === undefined && was.readW() === undefined,
                "WrapAliasSub: nested generic AliasRef Wrap<Wrap<undefined>> accepts undefined"
            );
            const wasBase: WrapAliasBase = was;
            wasBase.setW(null);
            assertThrowsTypeError(
                () => { was.readW(); },
                "WrapAliasSub: nested generic AliasRef Wrap<Wrap<undefined>> rejects null"
            );

            const nnus = new NonNullUtilSub(9);
            assert(nnus.absentThrew && nnus.readV() === 9, "NonNullUtilSub: NonNullable<T> rejects absent undefined");
            const nnusBase: NonNullUtilBase<number | null> = nnus;
            nnusBase.setV(null);
            assertThrowsTypeError(
                () => { nnus.readV(); },
                "NonNullUtilSub: NonNullable<T> rejects null"
            );

            const pus = new PickUtilSub({ a: 4 });
            assert(pus.absentThrew && pus.readV().a === 4, "PickUtilSub: Pick<T, 'a'> rejects absent undefined");
            const pusBase: PickUtilBase<{ a: number; b: string }> = pus;
            pusBase.setV(null);
            assertThrowsTypeError(
                () => { pus.readV(); },
                "PickUtilSub: Pick<T, 'a'> rejects null"
            );

            // Utility inside a union (`Pick<T, 'a'> | number`), `Partial<unknown>`,
            // `keyof T`, `ReturnType`, `Exclude`, `Extract`, and `FlatArray`.
            const puv = new PickUnionSub(7);
            assert(puv.absentThrew && puv.readV() === 7, "PickUnionSub: Pick<T, 'a'> | number rejects absent undefined");
            const puvBase: PickUnionBase<{ a: number; b: string }> = puv;
            puvBase.setV(null);
            assertThrowsTypeError(
                () => { puv.readV(); },
                "PickUnionSub: Pick<T, 'a'> | number rejects null"
            );

            const punks = new PartialUnknownSub({});
            assert(punks.absentThrew, "PartialUnknownSub: Partial<unknown> ({}) rejects absent undefined");
            const punksBase: PartialUtilBase<unknown> = punks;
            punksBase.setV(null);
            assertThrowsTypeError(
                () => { punks.readV(); },
                "PartialUnknownSub: Partial<unknown> ({}) rejects null"
            );

            const ks = new KeySub("a");
            assert(ks.absentThrew && ks.readK() === "a", "KeySub: keyof T rejects absent undefined");
            const ksBase: KeyBase<{ a: number; b: string }> = ks;
            ksBase.setK(null);
            assertThrowsTypeError(
                () => { ks.readK(); },
                "KeySub: keyof T rejects null"
            );

            const rns = new RetNumSub(12);
            assert(rns.absentThrew && rns.readV() === 12, "RetNumSub: ReturnType<() => number> rejects absent undefined");
            const rnsBase: RetUtilBase<() => number> = rns;
            rnsBase.setV(null);
            assertThrowsTypeError(
                () => { rns.readV(); },
                "RetNumSub: ReturnType<() => number> rejects null"
            );

            const rvs = new RetVoidSub(undefined);
            assert(!rvs.absentThrew && rvs.readV() === undefined, "RetVoidSub: ReturnType<() => void> accepts undefined");
            const rvsBase: RetUtilBase<() => void> = rvs;
            rvsBase.setV(null);
            assertThrowsTypeError(
                () => { rvs.readV(); },
                "RetVoidSub: ReturnType<() => void> rejects null"
            );

            const rnulls = new RetNullableSub(null);
            assert(rnulls.absentThrew && rnulls.readV() === null, "RetNullableSub: ReturnType<() => number | null> accepts null, rejects absent undefined");

            const ens = new ExclNumSub(13);
            assert(ens.absentThrew && ens.readV() === 13, "ExclNumSub: Exclude<T, null | undefined> rejects absent undefined");
            const ensBase: ExclUtilBase<number | null | undefined> = ens;
            ensBase.setV(null);
            assertThrowsTypeError(
                () => { ens.readV(); },
                "ExclNumSub: Exclude<T, null | undefined> rejects null"
            );

            const eus = new ExclUnknownSub(null);
            assert(!eus.absentThrew && eus.readV() === null, "ExclUnknownSub: Exclude<unknown, null | undefined> accepts null and undefined");

            const evs = new ExclVoidSub(undefined);
            assert(!evs.absentThrew && evs.readV() === undefined, "ExclVoidSub: Exclude<void, null | undefined> accepts undefined");
            const evsBase: ExclUtilBase<void> = evs;
            evsBase.setV(null);
            assertThrowsTypeError(
                () => { evs.readV(); },
                "ExclVoidSub: Exclude<void, null | undefined> rejects null"
            );

            const xns = new ExtrNumSub(14);
            assert(xns.absentThrew && xns.readV() === 14, "ExtrNumSub: Extract<T, number> rejects absent undefined");
            const xnsBase: ExtrUtilBase<number | null> = xns;
            xnsBase.setV(null);
            assertThrowsTypeError(
                () => { xns.readV(); },
                "ExtrNumSub: Extract<T, number> rejects null"
            );

            const fns = new FlatNumSub(15);
            assert(fns.absentThrew && fns.readV() === 15, "FlatNumSub: FlatArray<number[][], 1> rejects absent undefined");
            const fnsBase: FlatUtilBase<number[][]> = fns;
            fnsBase.setV(null);
            assertThrowsTypeError(
                () => { fns.readV(); },
                "FlatNumSub: FlatArray<number[][], 1> rejects null"
            );

            const fzs = new FlatZeroSub([1]);
            assert(fzs.absentThrew && fzs.readV()[0] === 1, "FlatZeroSub: FlatArray<(number | null)[][], 0> rejects absent undefined");
            const fzsBase: FlatZeroBase<(number | null)[][]> = fzs;
            fzsBase.setV(null);
            assertThrowsTypeError(
                () => { fzs.readV(); },
                "FlatZeroSub: FlatArray<(number | null)[][], 0> rejects null"
            );

            const fots = new FlatOptTupleSub(undefined);
            assert(!fots.absentThrew && fots.readV() === undefined, "FlatOptTupleSub: FlatArray<[number, string?], 0> accepts undefined");
            const fotsBase: FlatZeroBase<[number, string?]> = fots;
            fotsBase.setV(null);
            assertThrowsTypeError(
                () => { fots.readV(); },
                "FlatOptTupleSub: FlatArray<[number, string?], 0> rejects null"
            );

            const rps = new RecPickSub({ a: 8 });
            assert(rps.absentThrew, "RecPickSub: recursive alias wrapping Pick rejects absent undefined");
            const rpsBase: RecPickBase<{ a: number; b: string }> = rps;
            rpsBase.setV(null);
            assertThrowsTypeError(
                () => { rps.readV(); },
                "RecPickSub: recursive alias wrapping Pick rejects null"
            );

            // Composed utilities + parameterized factory guard (`field_guards::body`).
            const nes = new NestedExclSub(16);
            assert(nes.absentThrew && nes.readV() === 16, "NestedExclSub: Exclude<Exclude<T, undefined>, null> rejects absent undefined");
            const nesBase: NestedExclBase<number | null | undefined> = nes;
            nesBase.setV(null);
            assertThrowsTypeError(
                () => { nes.readV(); },
                "NestedExclSub: Exclude<Exclude<T, undefined>, null> rejects null"
            );

            const prus = new PartialRetUnknownSub({});
            assert(prus.absentThrew, "PartialRetUnknownSub: Partial<ReturnType<() => unknown>> rejects absent undefined");
            const prusBase: PartialRetBase<() => unknown> = prus;
            prusBase.setV(null);
            assertThrowsTypeError(
                () => { prus.readV(); },
                "PartialRetUnknownSub: Partial<ReturnType<() => unknown>> rejects null"
            );

            const fnos = new FlatNegOneSub([null]);
            assert(fnos.absentThrew && fnos.readV().length === 1, "FlatNegOneSub: FlatArray<null[], -1> rejects absent undefined");
            const fnosBase: FlatNegOneBase<null[]> = fnos;
            fnosBase.setV(null);
            assertThrowsTypeError(
                () => { fnos.readV(); },
                "FlatNegOneSub: FlatArray<null[], -1> rejects null"
            );

            const gnnw = makeGenNonNullWrap<number | null>(21);
            assert(gnnw.absentThrew && gnnw.readN() === 21, "GenNonNullWrap: parameterized NonNullable<U> guard rejects absent undefined");
            const gnnwBase: GenNullBase<NonNullable<number | null>> = gnnw;
            gnnwBase.setN(null);
            assertThrowsTypeError(
                () => { gnnw.readN(); },
                "GenNonNullWrap: parameterized NonNullable<U> guard rejects null"
            );

            // `bigint | null` -> `bigint` postfix `++` rejects `null` on abstract and concrete slots.
            const bns = new BigIntNullSub();
            assert(bns.bumpB() === 2n && bns.bumpOwn() === 3n && bns.b === 4n, "BigIntNullSub: valid ++");
            const bnsBase: BigIntNullBase = bns;
            bnsBase.setB(null);
            assertThrowsTypeError(
                () => { bns.bumpB(); },
                "BigIntNullSub: abstract bigint ++ rejects null"
            );
            assertThrowsTypeError(
                () => { bns.bumpOwn(); },
                "BigIntNullSub: direct bigint ++ rejects null"
            );

            const nwo = new NullWriteOnlySub();
            assert(nwo.absentThrew, "NullWriteOnlySub: setter-only NonNull rejects absent undefined");

            const wo = new WriteOnlySub();
            const woBase: WriteOnlyBase = wo;
            woBase.w = 9;
            assert(wo.last === 9, "WriteOnlySub: setter invoked");
            const woRead: unknown = woBase.readW();
            assert(woRead === undefined, "WriteOnlySub: getter-less read returns undefined");
            const woBump = woBase.bumpW();
            assert(
                Number.isNaN(woBump) && Number.isNaN(wo.last),
                "WriteOnlySub: ++ without any getter yields NaN and calls setter"
            );

            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            mark_class_field_abstract(ast, "PrimBase", "x");
            mark_class_field_abstract(ast, "NarrowBase", "v");
            mark_class_field_abstract(ast, "NarrowMid", "v");
            mark_class_field_abstract(ast, "NullBase", "n");
            mark_class_field_abstract(ast, "NullMid", "n");
            mark_class_field_abstract(ast, "GenNullBase", "n");
            mark_class_field_abstract(ast, "GenNullMid", "n");
            mark_class_field_abstract(ast, "OptNullBase", "n");
            mark_class_field_abstract(ast, "OptNullMid", "n");
            mark_class_field_abstract(ast, "EmptyObjBase", "v");
            mark_class_field_abstract(ast, "EmptyObjMid", "v");
            mark_class_field_abstract(ast, "NonPrimBase", "v");
            mark_class_field_abstract(ast, "NonPrimMid", "v");
            mark_class_field_abstract(ast, "RecAliasBase", "node");
            mark_class_field_abstract(ast, "RecAliasMid", "node");
            mark_class_field_abstract(ast, "WrapAliasBase", "w");
            mark_class_field_abstract(ast, "WrapAliasMid", "w");
            mark_class_field_abstract(ast, "NonNullUtilBase", "v");
            mark_class_field_abstract(ast, "NonNullUtilMid", "v");
            mark_class_field_abstract(ast, "PickUtilBase", "v");
            mark_class_field_abstract(ast, "PickUtilMid", "v");
            mark_class_field_abstract(ast, "PickUnionBase", "v");
            mark_class_field_abstract(ast, "PickUnionMid", "v");
            mark_class_field_abstract(ast, "PartialUtilBase", "v");
            mark_class_field_abstract(ast, "PartialUtilMid", "v");
            mark_class_field_abstract(ast, "KeyBase", "k");
            mark_class_field_abstract(ast, "KeyMid", "k");
            mark_class_field_abstract(ast, "RetUtilBase", "v");
            mark_class_field_abstract(ast, "RetUtilMid", "v");
            mark_class_field_abstract(ast, "ExclUtilBase", "v");
            mark_class_field_abstract(ast, "ExclUtilMid", "v");
            mark_class_field_abstract(ast, "ExtrUtilBase", "v");
            mark_class_field_abstract(ast, "ExtrUtilMid", "v");
            mark_class_field_abstract(ast, "FlatUtilBase", "v");
            mark_class_field_abstract(ast, "FlatUtilMid", "v");
            mark_class_field_abstract(ast, "FlatZeroBase", "v");
            mark_class_field_abstract(ast, "FlatZeroMid", "v");
            mark_class_field_abstract(ast, "RecPickBase", "v");
            mark_class_field_abstract(ast, "RecPickMid", "v");
            mark_class_field_abstract(ast, "NestedExclBase", "v");
            mark_class_field_abstract(ast, "NestedExclMid", "v");
            mark_class_field_abstract(ast, "PartialRetBase", "v");
            mark_class_field_abstract(ast, "PartialRetMid", "v");
            mark_class_field_abstract(ast, "FlatNegOneBase", "v");
            mark_class_field_abstract(ast, "FlatNegOneMid", "v");
            mark_class_field_abstract(ast, "BigIntNullBase", "b");
            mark_class_field_abstract(ast, "BigIntNullMid", "b");
            rename_class_accessors(ast, &["NullWriteOnlySub"], "_n", "n");
            mark_class_field_abstract(ast, "WriteOnlyBase", "w");
            rename_class_accessors(ast, &["WriteOnlySub"], "_w", "w");
        }),
        "ok"
    );
}

#[test]
fn abstract_property_non_null_utility_narrowing() {
    let source = r#"
        class GenNullBase<T> {
            n: T | null = null;
            setN(v: T | null): void { this.n = v; }
        }

        class GenNullMid<T> extends GenNullBase<T> {
            n: T;
            absentThrew: boolean = false;
            constructor(init: T) {
                super();
                try {
                    const _v: T = this.readN();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.n = init;
            }
            readN(): T { return this.n; }
        }

        class GenUnknownSub extends GenNullMid<unknown> {}
        class GenEmptyObjSub extends GenNullMid<{}> {}
        class GenObjectSub extends GenNullMid<object> {}

        class FlatZeroBase<A> {
            v: FlatArray<A, 0> | null = null;
            setV(x: FlatArray<A, 0> | null): void { this.v = x; }
        }

        class FlatZeroMid<A> extends FlatZeroBase<A> {
            v: FlatArray<A, 0>;
            absentThrew: boolean = false;
            constructor(init: FlatArray<A, 0>) {
                super();
                try {
                    const _v: FlatArray<A, 0> = this.readV();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): FlatArray<A, 0> { return this.v; }
        }

        class FlatNonNullArrSub<T> extends FlatZeroMid<NonNullable<T>> {}
        class FlatReadonlySub<T> extends FlatZeroMid<Readonly<T>> {}
        class FlatPartialSub<T> extends FlatZeroMid<Partial<T>> {}
        class FlatParamsSub<F extends (...args: never[]) => unknown> extends FlatZeroMid<Parameters<F>> {}

        class PartialRetBase<F extends () => unknown> {
            v: Partial<ReturnType<F>> | null = null;
            setV(x: Partial<ReturnType<F>> | null): void { this.v = x; }
        }

        class PartialRetMid<F extends () => unknown> extends PartialRetBase<F> {
            v: Partial<ReturnType<F>>;
            absentThrew: boolean = false;
            constructor(init: Partial<ReturnType<F>>) {
                super();
                try {
                    const _v: Partial<ReturnType<F>> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Partial<ReturnType<F>> { return this.v; }
        }

        class PartialRetUnionSub extends PartialRetMid<(() => unknown) | (() => null)> {}

        class RetNonNullBase<F extends (() => unknown) | null> {
            v: ReturnType<NonNullable<F>> | null = null;
            setV(x: ReturnType<NonNullable<F>> | null): void { this.v = x; }
        }

        class RetNonNullMid<F extends (() => unknown) | null> extends RetNonNullBase<F> {
            v: ReturnType<NonNullable<F>>;
            absentThrew: boolean = false;
            constructor(init: ReturnType<NonNullable<F>>) {
                super();
                try {
                    const _v: ReturnType<NonNullable<F>> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): ReturnType<NonNullable<F>> { return this.v; }
        }

        class RetNonNullSub extends RetNonNullMid<(() => number) | null> {}

        class RetGenBase<F extends (...args: never[]) => unknown> {
            v: ReturnType<F> | null = null;
            setV(x: ReturnType<F> | null): void { this.v = x; }
        }

        class RetGenMid<F extends (...args: never[]) => unknown> extends RetGenBase<F> {
            v: ReturnType<F>;
            absentThrew: boolean = false;
            constructor(init: ReturnType<F>) {
                super();
                try {
                    const _v: ReturnType<F> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): ReturnType<F> { return this.v; }
        }

        type GenNumFn = <X extends number>(x: X) => X;
        class RetGenericFnSub extends RetGenMid<GenNumFn> {}

        class ExclRetBase<T, F extends () => unknown> {
            v: Exclude<T, ReturnType<F>> | null = null;
            setV(x: Exclude<T, ReturnType<F>> | null): void { this.v = x; }
        }

        class ExclRetMid<T, F extends () => unknown> extends ExclRetBase<T, F> {
            v: Exclude<T, ReturnType<F>>;
            absentThrew: boolean = false;
            constructor(init: Exclude<T, ReturnType<F>>) {
                super();
                try {
                    const _v: Exclude<T, ReturnType<F>> = this.readV();
                    assert(_v === init);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Exclude<T, ReturnType<F>> { return this.v; }
        }

        class ExclRetNullSub extends ExclRetMid<number | null, () => null> {}

        // Non-generic `unknown -> {}` narrowing (Shape({}) alongside `Type::Unknown`
        // in `runtime_type_tests`), plus deferred `Exclude`/`Extract`/`FlatArray`
        // monotonicity and union-top (`{} | null | undefined`) edge cases.
        class UnknownBase {
            v: unknown = null;
            setV(x: unknown): void { this.v = x; }
        }

        class EmptyObjFromUnknownSub extends UnknownBase {
            v: {} = { ok: true };
            readV(): {} { return this.v; }
        }

        class PartialExclBase<T> {
            v: Partial<Exclude<unknown, T> | null> | null = null;
            setV(x: Partial<Exclude<unknown, T> | null> | null): void { this.v = x; }
        }

        class PartialExclMid<T> extends PartialExclBase<T> {
            v: Partial<Exclude<unknown, T> | null>;
            absentThrew: boolean = false;
            constructor(init: Partial<Exclude<unknown, T> | null>) {
                super();
                try {
                    const _v: Partial<Exclude<unknown, T> | null> = this.readV();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Partial<Exclude<unknown, T> | null> { return this.v; }
        }

        class PartialExclUnknownSub extends PartialExclMid<unknown> {}

        class PartialFlatDepthBase<D extends number> {
            v: Partial<FlatArray<unknown[], D> | null> | null = null;
            setV(x: Partial<FlatArray<unknown[], D> | null> | null): void { this.v = x; }
        }

        class PartialFlatDepthMid<D extends number> extends PartialFlatDepthBase<D> {
            v: Partial<FlatArray<unknown[], D> | null>;
            constructor(init: Partial<FlatArray<unknown[], D> | null>) {
                super();
                this.v = init;
            }
            readV(): Partial<FlatArray<unknown[], D> | null> { return this.v; }
        }

        class PartialFlatNegOneSub extends PartialFlatDepthMid<-1> {}

        class ExclUnionTopBase<F extends () => unknown> {
            v: Exclude<ReturnType<F>, {} | null | undefined> | null = null;
            setV(x: Exclude<ReturnType<F>, {} | null | undefined> | null): void { this.v = x; }
        }

        class ExclUnionTopMid<F extends () => unknown> extends ExclUnionTopBase<F> {
            v: Exclude<ReturnType<F>, {} | null | undefined>;
            absentThrew: boolean = false;
            constructor(init: Exclude<ReturnType<F>, {} | null | undefined>) {
                super();
                try {
                    const _v: Exclude<ReturnType<F>, {} | null | undefined> = this.readV();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Exclude<ReturnType<F>, {} | null | undefined> { return this.v; }
        }

        class ExclUnionTopVoidSub extends ExclUnionTopMid<() => void> {}

        class ExtrMayTopBase<U> {
            v: Extract<unknown, NonNullable<U> | null | undefined> | null = null;
            setV(x: Extract<unknown, NonNullable<U> | null | undefined> | null): void { this.v = x; }
        }

        class ExtrMayTopMid<U> extends ExtrMayTopBase<U> {
            v: Extract<unknown, NonNullable<U> | null | undefined>;
            absentThrew: boolean = false;
            constructor(init: Extract<unknown, NonNullable<U> | null | undefined>) {
                super();
                try {
                    const _v: Extract<unknown, NonNullable<U> | null | undefined> = this.readV();
                    assert(_v === init || _v === undefined);
                } catch (e) {
                    this.absentThrew = e instanceof TypeError;
                }
                this.v = init;
            }
            readV(): Extract<unknown, NonNullable<U> | null | undefined> { return this.v; }
        }

        class ExtrMayTopUnknownSub extends ExtrMayTopMid<unknown> {}

        // Antitone `Extract` inside `Exclude`, union-top requiring `undefined`
        // rather than `void`, and recursive `AliasRef` inside `Extract`/`ReturnType`.
        class ExclExtrNullBase<U> {
            v: Exclude<null, Extract<unknown, null | U>> | null = null;
            setV(x: Exclude<null, Extract<unknown, null | U>> | null): void { this.v = x; }
        }

        class ExclExtrNullMid<U> extends ExclExtrNullBase<U> {
            v: Exclude<null, Extract<unknown, null | U>>;
            constructor(init: Exclude<null, Extract<unknown, null | U>>) {
                super();
                this.v = init;
            }
            readV(): Exclude<null, Extract<unknown, null | U>> { return this.v; }
        }

        class ExclExtrNullNumSub extends ExclExtrNullMid<number> {}

        class ExclVoidUnionBase<T> {
            v: Exclude<T, {} | null | void> | null = null;
            setV(x: Exclude<T, {} | null | void> | null): void { this.v = x; }
        }

        class ExclVoidUnionMid<T> extends ExclVoidUnionBase<T> {
            v: Exclude<T, {} | null | void>;
            constructor(init: Exclude<T, {} | null | void>) {
                super();
                this.v = init;
            }
            readV(): Exclude<T, {} | null | void> { return this.v; }
        }

        class ExclVoidUnionUnknownSub extends ExclVoidUnionMid<unknown> {}

        type WrapNull<T> = T | { nested: WrapNull<WrapNull<T>> };
        type InnerNull = NonNullable<WrapNull<null>>["nested"];

        class ExclExtrRecBase<T> {
            v: Exclude<null, Extract<T, null>> | null = null;
            setV(x: Exclude<null, Extract<T, null>> | null): void { this.v = x; }
        }

        class ExclExtrRecMid<T> extends ExclExtrRecBase<T> {
            v: Exclude<null, Extract<T, null>>;
            constructor(init: Exclude<null, Extract<T, null>>) {
                super();
                this.v = init;
            }
            readV(): Exclude<null, Extract<T, null>> { return this.v; }
        }

        class ExclExtrRecSub extends ExclExtrRecMid<InnerNull> {}

        class ExclRetRecBase<F extends () => unknown> {
            v: Exclude<unknown, {} | ReturnType<F> | undefined> | null = null;
            setV(x: Exclude<unknown, {} | ReturnType<F> | undefined> | null): void { this.v = x; }
        }

        class ExclRetRecMid<F extends () => unknown> extends ExclRetRecBase<F> {
            v: Exclude<unknown, {} | ReturnType<F> | undefined>;
            constructor(init: Exclude<unknown, {} | ReturnType<F> | undefined>) {
                super();
                this.v = init;
            }
            readV(): Exclude<unknown, {} | ReturnType<F> | undefined> { return this.v; }
        }

        class ExclRetRecSub extends ExclRetRecMid<() => InnerNull> {}

        // Non-monotonicity of homomorphic utilities in `unknown`:
        // `Partial<T | null>` and `FlatArray<Readonly<T | unknown[]>, 0>` at `T = unknown`.
        class ExclPartialBase<T> {
            v: Exclude<null, Partial<T | null>> | null = null;
            setV(x: Exclude<null, Partial<T | null>> | null): void { this.v = x; }
        }

        class ExclPartialMid<T> extends ExclPartialBase<T> {
            v: Exclude<null, Partial<T | null>>;
            constructor(init: Exclude<null, Partial<T | null>>) {
                super();
                this.v = init;
            }
            readV(): Exclude<null, Partial<T | null>> { return this.v; }
        }

        class ExclPartialUnknownSub extends ExclPartialMid<unknown> {}

        class PartialFlatReadonlyUnionBase<T> {
            v: Partial<FlatArray<Readonly<T | unknown[]>, 0> | null> | null = null;
            setV(x: Partial<FlatArray<Readonly<T | unknown[]>, 0> | null> | null): void { this.v = x; }
        }

        class PartialFlatReadonlyUnionMid<T> extends PartialFlatReadonlyUnionBase<T> {
            v: Partial<FlatArray<Readonly<T | unknown[]>, 0> | null>;
            constructor(init: Partial<FlatArray<Readonly<T | unknown[]>, 0> | null>) {
                super();
                this.v = init;
            }
            readV(): Partial<FlatArray<Readonly<T | unknown[]>, 0> | null> { return this.v; }
        }

        class PartialFlatReadonlyUnionSub extends PartialFlatReadonlyUnionMid<unknown> {}

        // Multi-depth `FlatArray` union (`-1 | 0`) widens `flat_predecessor(-1)` to
        // all depths, unwrapping all nested array layers.
        class FlatUnionDepthBase<A> {
            v: FlatArray<A, -1 | 0> | null = null;
            setV(x: FlatArray<A, -1 | 0> | null): void { this.v = x; }
        }

        class FlatUnionDepthMid<A> extends FlatUnionDepthBase<A> {
            v: FlatArray<A, -1 | 0>;
            constructor(init: FlatArray<A, -1 | 0>) {
                super();
                this.v = init;
            }
            readV(): FlatArray<A, -1 | 0> { return this.v; }
        }

        class FlatUnionDepthNullSub extends FlatUnionDepthMid<null[][]> {}

        function assertThrowsTypeError(fn: () => void, msg: string): void {
            let threw = false;
            try {
                fn();
            } catch (e) {
                threw = e instanceof TypeError;
            }
            assert(threw, msg);
        }

        function main(): string {
            // Instantiate `GenNullMid<unknown>` first so `runtime_type_tests`
            // has `Type::Unknown => Shape(Type::Unknown)`, then verify `{}` and
            // `object` (which also lower to `Type::Unknown`) still enforce `NonNull`.
            const gu = new GenUnknownSub(null);
            assert(!gu.absentThrew && gu.readN() === null, "GenNullMid<unknown> accepts null and undefined");

            const geo = new GenEmptyObjSub({ ok: true });
            assert(geo.absentThrew, "GenNullMid<{}> rejects absent undefined");
            const geoBase: GenNullBase<{}> = geo;
            geoBase.setN(null);
            assertThrowsTypeError(() => { geo.readN(); }, "GenNullMid<{}> rejects null");

            const go = new GenObjectSub({ ok: true });
            assert(go.absentThrew, "GenNullMid<object> rejects absent undefined");
            const goBase: GenNullBase<object> = go;
            goBase.setN(null);
            assertThrowsTypeError(() => { go.readN(); }, "GenNullMid<object> rejects null");

            // `FlatArray` over `NonNullable`, `Readonly`, `Partial`, and `Parameters`.
            const fnna = new FlatNonNullArrSub<(number | null)[] | null>(null);
            assert(fnna.absentThrew && fnna.readV() === null, "FlatArray<NonNullable<(number | null)[] | null>, 0> accepts null, rejects undefined");

            const fnn = new FlatNonNullArrSub<number[] | null>(5);
            assert(fnn.absentThrew && fnn.readV() === 5, "FlatArray<NonNullable<number[] | null>, 0> rejects absent undefined");
            const fnnBase: FlatZeroBase<NonNullable<number[] | null>> = fnn;
            fnnBase.setV(null);
            assertThrowsTypeError(() => { fnn.readV(); }, "FlatArray<NonNullable<number[] | null>, 0> rejects null");

            const fro = new FlatReadonlySub<unknown>({ ok: true });
            assert(fro.absentThrew, "FlatArray<Readonly<unknown>, 0> rejects absent undefined");
            const froBase: FlatZeroBase<Readonly<unknown>> = fro;
            froBase.setV(null);
            assertThrowsTypeError(() => { fro.readV(); }, "FlatArray<Readonly<unknown>, 0> rejects null");

            const froa = new FlatReadonlySub<unknown[]>(null);
            assert(!froa.absentThrew && froa.readV() === null, "FlatArray<Readonly<unknown[]>, 0> accepts null and undefined");

            const fp = new FlatPartialSub<number[]>(undefined);
            assert(!fp.absentThrew && fp.readV() === undefined, "FlatArray<Partial<number[]>, 0> accepts undefined");

            const fpar = new FlatParamsSub<(x: number | null) => void>(null);
            assert(fpar.readV() === null, "FlatArray<Parameters<(x: number | null) => void>, 0> accepts null");

            // `unknown` union absorption in `Partial<ReturnType<(() => unknown) | (() => null)>>`.
            const pru = new PartialRetUnionSub({ ok: true });
            assert(pru.absentThrew, "Partial<ReturnType<(() => unknown) | (() => null)>> rejects absent undefined");
            const pruBase: PartialRetBase<(() => unknown) | (() => null)> = pru;
            pruBase.setV(null);
            assertThrowsTypeError(() => { pru.readV(); }, "Partial<ReturnType<(() => unknown) | (() => null)>> rejects null");

            // `ReturnType<NonNullable<...>>` and generic function `ReturnType<<X extends number>() => X>`.
            const rnn = new RetNonNullSub(7);
            assert(rnn.absentThrew && rnn.readV() === 7, "ReturnType<NonNullable<(() => number) | null>> rejects absent undefined");
            const rnnBase: RetNonNullBase<(() => number) | null> = rnn;
            rnnBase.setV(null);
            assertThrowsTypeError(() => { rnn.readV(); }, "ReturnType<NonNullable<(() => number) | null>> rejects null");

            const rgf = new RetGenericFnSub(8);
            assert(rgf.absentThrew && rgf.readV() === 8, "ReturnType<<X extends number>(x: X) => X> rejects absent undefined");
            const rgfBase: RetGenBase<GenNumFn> = rgf;
            rgfBase.setV(null);
            assertThrowsTypeError(() => { rgf.readV(); }, "ReturnType<<X extends number>(x: X) => X> rejects null");

            // `Exclude<number | null, ReturnType<() => null>>`.
            const ern = new ExclRetNullSub(9);
            assert(ern.absentThrew && ern.readV() === 9, "Exclude<number | null, ReturnType<() => null>> rejects absent undefined");
            const ernBase: ExclRetBase<number | null, () => null> = ern;
            ernBase.setV(null);
            assertThrowsTypeError(() => { ern.readV(); }, "Exclude<number | null, ReturnType<() => null>> rejects null");

            // Non-generic `unknown -> {}` must not collide with `runtime_type_tests[Type::Unknown]`.
            const eou = new EmptyObjFromUnknownSub();
            const eouBase: UnknownBase = eou;
            eouBase.setV(null);
            assertThrowsTypeError(() => { eou.readV(); }, "unknown -> {} rejects null");
            eouBase.setV(undefined);
            assertThrowsTypeError(() => { eou.readV(); }, "unknown -> {} rejects undefined");

            // `Partial<Exclude<unknown, T> | null>` at `T = unknown` admits `null`.
            const peu = new PartialExclUnknownSub(null);
            assert(peu.readV() === null, "Partial<Exclude<unknown, unknown> | null> accepts null");

            // `Partial<FlatArray<unknown[], D> | null>` at `D = -1` admits `null`.
            const pfn = new PartialFlatNegOneSub(null);
            assert(pfn.readV() === null, "Partial<FlatArray<unknown[], -1> | null> accepts null");

            // `Exclude<ReturnType<() => void>, {} | null | undefined>` is `void` (accepts `undefined`, rejects `null`).
            const eut = new ExclUnionTopVoidSub(undefined);
            assert(!eut.absentThrew && eut.readV() === undefined, "Exclude<void, {} | null | undefined> accepts undefined");
            const eutBase: ExclUnionTopBase<() => void> = eut;
            eutBase.setV(null);
            assertThrowsTypeError(() => { eut.readV(); }, "Exclude<void, {} | null | undefined> rejects null");

            // `Extract<unknown, NonNullable<U> | null | undefined>` at `U = unknown` is `unknown` (accepts `null` and `undefined`).
            const emt = new ExtrMayTopUnknownSub(null);
            assert(!emt.absentThrew && emt.readV() === null, "Extract<unknown, NonNullable<unknown> | null | undefined> accepts null and undefined");

            // `Exclude<null, Extract<unknown, null | number>> = null`.
            const een = new ExclExtrNullNumSub(null);
            assert(een.readV() === null, "Exclude<null, Extract<unknown, null | number>> accepts null");

            // `Exclude<unknown, {} | null | void> = unknown` (Submilli `holds_every_value` requires `undefined`, not `void`).
            const evu = new ExclVoidUnionUnknownSub(null);
            assert(evu.readV() === null, "Exclude<unknown, {} | null | void> accepts null");

            // Recursive `AliasRef` inside `Extract` / `ReturnType` under `Exclude`.
            const eer = new ExclExtrRecSub(null);
            assert(eer.readV() === null, "Exclude<null, Extract<InnerNull, null>> accepts null");

            const err = new ExclRetRecSub(null);
            assert(err.readV() === null, "Exclude<unknown, {} | ReturnType<() => InnerNull> | undefined> accepts null");

            // Non-monotonicity in `unknown` under `Partial` and `FlatArray<Readonly<...>>`.
            const epu = new ExclPartialUnknownSub(null);
            assert(epu.readV() === null, "Exclude<null, Partial<unknown | null>> accepts null");

            const pfru = new PartialFlatReadonlyUnionSub(null);
            assert(pfru.readV() === null, "Partial<FlatArray<Readonly<unknown | unknown[]>, 0> | null> accepts null");

            const fudn = new FlatUnionDepthNullSub(null);
            assert(fudn.readV() === null, "FlatArray<null[][], -1 | 0> unwraps all layers and accepts null");

            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            mark_class_field_abstract(ast, "GenNullBase", "n");
            mark_class_field_abstract(ast, "GenNullMid", "n");
            mark_class_field_abstract(ast, "FlatZeroBase", "v");
            mark_class_field_abstract(ast, "FlatZeroMid", "v");
            mark_class_field_abstract(ast, "PartialRetBase", "v");
            mark_class_field_abstract(ast, "PartialRetMid", "v");
            mark_class_field_abstract(ast, "RetNonNullBase", "v");
            mark_class_field_abstract(ast, "RetNonNullMid", "v");
            mark_class_field_abstract(ast, "RetGenBase", "v");
            mark_class_field_abstract(ast, "RetGenMid", "v");
            mark_class_field_abstract(ast, "ExclRetBase", "v");
            mark_class_field_abstract(ast, "ExclRetMid", "v");
            mark_class_field_abstract(ast, "UnknownBase", "v");
            mark_class_field_abstract(ast, "PartialExclBase", "v");
            mark_class_field_abstract(ast, "PartialExclMid", "v");
            mark_class_field_abstract(ast, "PartialFlatDepthBase", "v");
            mark_class_field_abstract(ast, "PartialFlatDepthMid", "v");
            mark_class_field_abstract(ast, "ExclUnionTopBase", "v");
            mark_class_field_abstract(ast, "ExclUnionTopMid", "v");
            mark_class_field_abstract(ast, "ExtrMayTopBase", "v");
            mark_class_field_abstract(ast, "ExtrMayTopMid", "v");
            mark_class_field_abstract(ast, "ExclExtrNullBase", "v");
            mark_class_field_abstract(ast, "ExclExtrNullMid", "v");
            mark_class_field_abstract(ast, "ExclVoidUnionBase", "v");
            mark_class_field_abstract(ast, "ExclVoidUnionMid", "v");
            mark_class_field_abstract(ast, "ExclExtrRecBase", "v");
            mark_class_field_abstract(ast, "ExclExtrRecMid", "v");
            mark_class_field_abstract(ast, "ExclRetRecBase", "v");
            mark_class_field_abstract(ast, "ExclRetRecMid", "v");
            mark_class_field_abstract(ast, "ExclPartialBase", "v");
            mark_class_field_abstract(ast, "ExclPartialMid", "v");
            mark_class_field_abstract(ast, "PartialFlatReadonlyUnionBase", "v");
            mark_class_field_abstract(ast, "PartialFlatReadonlyUnionMid", "v");
            mark_class_field_abstract(ast, "FlatUnionDepthBase", "v");
            mark_class_field_abstract(ast, "FlatUnionDepthMid", "v");
        }),
        "ok"
    );
}

/// The members of `abstract-member.ts` commented `abstract`, by class.
const ABSTRACT_MEMBERS: [(&str, &str); 18] = [
    ("Shape", "area"),
    ("B0", "x"),
    ("B1", "m"),
    ("B2", "f"),
    ("B3", "v"),
    ("G", "id"),
    ("T0", "toString"),
    ("B5", "y"),
    ("B4", "x"),
    ("B6", "m"),
    ("B6", "g"),
    ("B8", "m"),
    ("A9", "m"),
    ("B9", "m"),
    ("B10", "m"),
    ("B11", "m"),
    ("C11", "m"),
    ("R1", "m"),
];

#[test]
fn abstract_member_defines_nothing_on_the_prototype() {
    let source = include_str!("typed_value_sources/abstract-member.ts");
    assert_eq!(
        run(source, |ast| {
            for (class, member) in ABSTRACT_MEMBERS {
                mark_class_member_abstract(ast, class, member, None);
            }
            for class in ["B10", "C10", "C11"] {
                drop_last_param(ast, class, "m");
            }
            rename_shadow_fields(ast, 6);
            let mut replaced = 0;
            for id in ast.stmt_ids().unwrap() {
                let stmt = ast.try_stmt(id).unwrap().clone();
                let TypedStmtKind::Expr(expr) = stmt.kind else {
                    continue;
                };
                let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(expr).unwrap().kind
                else {
                    continue;
                };
                let name = match mangled.as_str() {
                    "main#writeG" => "g",
                    "main#writeX" => "x",
                    _ => continue,
                };
                ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::AssignField {
                    receiver: args[0],
                    value: args[1],
                    name: Ident {
                        name: name.into(),
                        span: stmt.span,
                    },
                    private_name: None,
                };
                replaced += 1;
            }
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                let TypedExprKind::Call { mangled, args, .. } = expr.kind else {
                    continue;
                };
                let name = Ident {
                    name: "m".into(),
                    span: expr.span,
                };
                let kind = match mangled.as_str() {
                    "main#deleteM" => TypedExprKind::DeleteField {
                        receiver: args[0],
                        name,
                    },
                    "main#readM" => TypedExprKind::FieldAccess {
                        receiver: args[0],
                        name,
                        private_name: None,
                    },
                    _ => continue,
                };
                ast.try_expr_mut(id).unwrap().kind = kind;
                replaced += 1;
            }
            assert_eq!(replaced, 4);
        }),
        [
            "9|9|7|true|true|area,side|true|false",
            "9|7|9|7|undefined",
            "9|false|true",
            "1|5|5",
            "4|true|false",
            "TypeError: f is not a function|3",
            "11|21|v|_v",
            "ab2",
            "[object Object]|own|own|own|own|own|n,s,toString",
            "undefined|undefined|false|3|3|true",
            "3|3|1|12|10|100|100|3|1",
            "120|300|120|100|100|3",
            "5|5|1|1|1|1|3|1|1|4|7|TypeError|false|true|false|4|true",
        ]
        .join(" // ")
    );
}

/// Marks the members named `member` on `class_name` abstract, leaving their
/// placeholder bodies, which codegen ignores: with `Some(kind)` only that
/// accessor half, with `None` the method or both accessor halves.
fn mark_class_member_abstract(
    ast: &mut TypedAst,
    class_name: &str,
    member: &str,
    kind: Option<submilli_engine::AccessorKind>,
) {
    use submilli_engine::{AccessorKind, TypedClassAccessor};
    let mut found = false;
    for decl in &mut ast.types {
        let submilli_engine::TypedTypeDecl::Class(class) = decl else {
            continue;
        };
        if class.name.name != class_name {
            continue;
        }
        for method in &mut class.methods {
            if kind.is_none() && method.name.name == member {
                method.abstract_member = true;
                found = true;
            }
        }
        for accessor in &mut class.accessors {
            let (name, half, abstract_member) = match accessor {
                TypedClassAccessor::Getter {
                    name,
                    abstract_member,
                    ..
                } => (name, AccessorKind::Get, abstract_member),
                TypedClassAccessor::Setter {
                    name,
                    abstract_member,
                    ..
                } => (name, AccessorKind::Set, abstract_member),
            };
            if name.name == member && kind.is_none_or(|kind| kind == half) {
                *abstract_member = true;
                found = true;
            }
        }
    }
    assert!(found, "expected member `{member}` on class `{class_name}`");
}

/// [`mark_class_member_abstract`] on a package's declaration, which a
/// consumer's codegen rebuilds the class's layout from.
fn mark_declared_member_abstract(
    declaration: &mut submilli_engine::PackageDeclaration,
    class_name: &str,
    member: &str,
    kind: Option<submilli_engine::AccessorKind>,
) {
    use submilli_engine::{AccessorKind, AccessorSig, TypeKind};
    let mut found = false;
    for sym in declaration
        .types
        .values_mut()
        .chain(declaration.runtime_types.values_mut())
    {
        let TypeKind::Class {
            methods, accessors, ..
        } = &mut sym.kind
        else {
            continue;
        };
        if sym.name != class_name {
            continue;
        }
        if kind.is_none()
            && let Some(method) = methods.get_mut(member)
        {
            method.abstract_member = true;
            found = true;
        }
        for accessor in accessors.iter_mut() {
            let (name, half, abstract_member) = match accessor {
                AccessorSig::Getter {
                    name,
                    abstract_member,
                    ..
                } => (name, AccessorKind::Get, abstract_member),
                AccessorSig::Setter {
                    name,
                    abstract_member,
                    ..
                } => (name, AccessorKind::Set, abstract_member),
            };
            if name == member && kind.is_none_or(|kind| kind == half) {
                *abstract_member = true;
                found = true;
            }
        }
    }
    assert!(
        found,
        "expected declared member `{member}` on class `{class_name}`"
    );
}

/// Drops the last parameter of method `method` on `class_name`.
fn drop_last_param(ast: &mut TypedAst, class_name: &str, method: &str) {
    let mut found = false;
    for decl in &mut ast.types {
        if let submilli_engine::TypedTypeDecl::Class(class) = decl
            && class.name.name == class_name
        {
            for m in &mut class.methods {
                if m.name.name == method {
                    m.params.pop();
                    found = true;
                }
            }
        }
    }
    assert!(found, "expected method `{method}` on class `{class_name}`");
}

/// Renames each `__shadow_x` field to `x`, marking it `over_prototype` as a
/// front end marks a field over a prototype member.
fn rename_shadow_fields(ast: &mut TypedAst, expected: usize) {
    let mut renamed = 0;
    for decl in &mut ast.types {
        if let submilli_engine::TypedTypeDecl::Class(class) = decl {
            for field in &mut class.fields {
                if let Some(real) = field.name.name.strip_prefix("__shadow_") {
                    field.name.name = real.to_string();
                    field.over_prototype = true;
                    renamed += 1;
                }
            }
        }
    }
    assert_eq!(renamed, expected);
}

fn mark_class_field_abstract(ast: &mut TypedAst, class_name: &str, field_name: &str) {
    let mut found = false;
    for decl in &mut ast.types {
        if let submilli_engine::TypedTypeDecl::Class(class) = decl
            && class.name.name == class_name
        {
            for field in &mut class.fields {
                if field.name.name == field_name {
                    field.abstract_property = true;
                    field.initializer = None;
                    found = true;
                }
            }
        }
    }
    assert!(
        found,
        "expected field `{field_name}` on class `{class_name}`"
    );
}

fn rename_class_accessors(ast: &mut TypedAst, class_names: &[&str], from: &str, to: &str) {
    let mut renamed = 0;
    for decl in &mut ast.types {
        if let submilli_engine::TypedTypeDecl::Class(class) = decl
            && class_names.contains(&class.name.name.as_str())
        {
            for accessor in &mut class.accessors {
                match accessor {
                    submilli_engine::TypedClassAccessor::Getter { name, .. }
                    | submilli_engine::TypedClassAccessor::Setter { name, .. }
                        if name.name == from =>
                    {
                        name.name = to.to_string();
                        renamed += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        renamed > 0,
        "expected accessor `{from}` on classes `{class_names:?}`"
    );
}

fn rename_class_method(ast: &mut TypedAst, class_name: &str, from: &str, to: &str) {
    let mut found = false;
    for decl in &mut ast.types {
        if let submilli_engine::TypedTypeDecl::Class(class) = decl
            && class.name.name == class_name
        {
            for method in &mut class.methods {
                if method.name.name == from {
                    method.name.name = to.to_string();
                    found = true;
                }
            }
        }
    }
    assert!(found, "expected method `{from}` on class `{class_name}`");
}

#[test]
fn alternate_front_end_class_method_override_arities_and_rest_conventions() {
    let source = r#"
        class EqRestBase {
            m(x: number): number { return x; }
        }
        class EqRestSub extends EqRestBase {
            m_impl(...xs: number[]): number {
                return xs.length * 100 + xs.reduce((a, b) => a + b, 0);
            }
        }

        class ExpandRestBase {
            m(x: number, y: number, ...zs: number[]): number {
                return x + y + zs.length;
            }
        }
        class ExpandRestSub extends ExpandRestBase {
            m_impl(...all: number[]): number {
                return all.length * 1000 + all.reduce((a, b) => a + b, 0);
            }
        }

        class ConsumeRestBase {
            m(...xs: number[]): number {
                return xs.length;
            }
        }
        class ConsumeRestSub extends ConsumeRestBase {
            m_impl(x: number = 10, ...ys: number[]): number {
                return x * 100 + ys.length * 10 + ys.reduce((a, b) => a + b, 0);
            }
        }

        class RestToFixedBase {
            m(...xs: number[]): number {
                return xs.length;
            }
        }
        class RestToFixedSub extends RestToFixedBase {
            m_impl(x: number = 10, y: number = 20): number {
                return x * 100 + y;
            }
        }

        class FewerBase {
            m(x: number, y: number): number {
                return x + y;
            }
        }
        class FewerSub extends FewerBase {
            m_impl(x: number): number {
                return x * 10;
            }
        }

        class ReactA {
            m(x: number): number { return x; }
        }
        class ReactB extends ReactA {
            m(x: number, y: number = 10): number { return x + y; }
        }
        class ReactC extends ReactB {
            m_impl(x: number): number { return x * 100; }
        }

        class GuardParent {
            v: unknown = null;
            setV(v: unknown): void { this.v = v; }
        }
        class GuardChild<T> extends GuardParent {
            v: T;
            constructor(v: T) { super(); this.v = v; }
            readV(): T { return this.v; }
        }
        function verifyRuntimeT<T>(sample: T, candidate: unknown): T {
            const g = new GuardChild<T>(sample);
            g.setV(candidate);
            return g.readV();
        }

        class GenChainA {
            m(sample: unknown, candidate: unknown): unknown { return candidate; }
        }
        class GenChainB extends GenChainA {
            m_impl<T>(sample: T, candidate: unknown): T {
                return verifyRuntimeT<T>(sample, candidate);
            }
        }
        class GenChainC extends GenChainB {
            m(sample: unknown, candidate: unknown, bonus: number = 5): unknown {
                return (candidate as number) + bonus;
            }
        }

        class GChainBase {
            id<T>(sample: T, candidate: unknown, extra?: number): T {
                return verifyRuntimeT<T>(sample, candidate);
            }
            id_chain(sample: number, candidate: unknown, extra?: number): number {
                return 0;
            }
        }
        class GChainSub extends GChainBase {
            id<T>(sample: T, candidate: unknown, extra: number = 10, tag: string = "ok"): T {
                if (tag.length === 0 || extra !== 10) throw new Error("bad default");
                return verifyRuntimeT<T>(sample, candidate);
            }
        }
        function maybeChain(flag: boolean): GChainBase | undefined {
            return flag ? new GChainSub() : undefined;
        }

        class StrOpt {
            toString_impl(radix?: number): string {
                return radix === undefined ? "opt:default" : `opt:${radix}`;
            }
        }
        class StrRest {
            toString_impl(...args: readonly number[]): string {
                return `rest:${args.length}`;
            }
        }
        class JsonSub {
            v: number = 7;
            toJson_impl(pretty?: boolean): string {
                return pretty === true ? `{"v": ${this.v}}` : `{"v":${this.v}}`;
            }
        }

        function main(): string {
            const eq = new EqRestSub();
            if ((eq as EqRestBase).m(7) !== 107) return "eq-base";
            if (eq.m_impl(1, 2, 3) !== 306) return "eq-sub-3";
            if (eq.m_impl() !== 0) return "eq-sub-0";

            const ex = new ExpandRestSub();
            if ((ex as ExpandRestBase).m(1, 2) !== 2003) return "ex-base-2";
            if ((ex as ExpandRestBase).m(1, 2, 3, 4) !== 4010) return "ex-base-4";
            if (ex.m_impl(5) !== 1005) return "ex-sub-1";

            const cr = new ConsumeRestSub();
            if ((cr as ConsumeRestBase).m() !== 1000) return "cr-base-0";
            if ((cr as ConsumeRestBase).m(3) !== 300) return "cr-base-1";
            if ((cr as ConsumeRestBase).m(3, 4, 5) !== 329) return "cr-base-3";
            if (cr.m_impl(2, 6) !== 216) return "cr-sub-2";

            const rf = new RestToFixedSub();
            if ((rf as RestToFixedBase).m() !== 1020) return "rf-base-0";
            if ((rf as RestToFixedBase).m(4) !== 420) return "rf-base-1";
            if ((rf as RestToFixedBase).m(4, 5, 99) !== 405) return "rf-base-3";
            if (rf.m_impl(7, 8) !== 708) return "rf-sub-2";

            const fw = new FewerSub();
            if ((fw as FewerBase).m(6, 99) !== 60) return "fw-base";
            if (fw.m_impl(6) !== 60) return "fw-sub";

            const rc = new ReactC();
            if ((rc as ReactA).m(3) !== 300) return "rc-as-a";
            if ((rc as ReactB).m(3, 99) !== 300) return "rc-as-b-2";
            if ((rc as ReactB).m(3) !== 300) return "rc-as-b-1";
            if (rc.m_impl(3) !== 300) return "rc-own";

            const gc = new GenChainC();
            if ((gc as GenChainA).m(0, 10) !== 15) return "gc-as-a";
            if ((gc as GenChainB).m_impl<number>(0, 10) !== 15) return "gc-as-b";
            if (gc.m(0, 10, 7) !== 17) return "gc-own";

            const gbOnly: GenChainB = new GenChainB();
            if (gbOnly.m_impl<number>(0, 9) !== 9) return "gb-ok";

            if (maybeChain(true)?.id_chain(0, 42) !== 42) return "chain-some";
            if (maybeChain(false)?.id_chain(0, 42) !== undefined) return "chain-none";
            let chainThrew = false;
            try {
                maybeChain(true)?.id_chain(0, "bad");
            } catch (e) {
                chainThrew = e instanceof TypeError;
            }
            if (!chainThrew) return "chain-cast";

            const so = new StrOpt();
            if (String(so as unknown) !== "opt:default") return "str-opt";
            const sr = new StrRest();
            if (String(sr as unknown) !== "rest:0") return "str-rest";
            const js = new JsonSub();
            if (JSON.stringify(js) !== `{"v":7}`) return "json-sub";

            return "ok";
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            for class_name in [
                "EqRestSub",
                "ExpandRestSub",
                "ConsumeRestSub",
                "RestToFixedSub",
                "FewerSub",
                "ReactC",
                "GenChainB",
            ] {
                rename_class_method(ast, class_name, "m_impl", "m");
            }
            for class_name in ["StrOpt", "StrRest"] {
                rename_class_method(ast, class_name, "toString_impl", "toString");
            }
            rename_class_method(ast, "JsonSub", "toJson_impl", "toJson");
            if let Some(submilli_engine::TypedTypeDecl::Class(c)) = ast
                .types
                .iter_mut()
                .find(|d| matches!(d, submilli_engine::TypedTypeDecl::Class(c) if c.name.name == "GChainBase"))
            {
                c.methods.retain(|m| m.name.name != "id_chain");
            }
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                match &mut expr.kind {
                    TypedExprKind::MethodCall {
                        member: submilli_engine::Member::Named(ident),
                        ..
                    }
                    | TypedExprKind::GenericMethodCall {
                        member: submilli_engine::Member::Named(ident),
                        ..
                    }
                    | TypedExprKind::FieldAccess { name: ident, .. }
                        if ident.name == "m_impl" =>
                    {
                        ident.name = "m".to_string();
                    }
                    TypedExprKind::OptionalChain { parts, .. } => {
                        for part in parts {
                            if let submilli_engine::TypedChainPart::MethodCall {
                                member: submilli_engine::Member::Named(ident),
                                type_args,
                                ..
                            } = part
                                && ident.name == "id_chain"
                            {
                                ident.name = "id".to_string();
                                *type_args = vec![Type::Number];
                            }
                        }
                    }
                    _ => {}
                }
            }
        }),
        "ok"
    );
}

#[test]
fn class_method_override_with_extra_params_across_package_boundary() {
    let dep_pkg = submilli_engine::compile::compile_package_checked(
        "@test/override_dep",
        submilli_engine::ModulePath::from("lib"),
        &[submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: r#"
                /** Unimported ancestor class in the dependency package. */
                export class UnimportedBase {
                    /**
                     * Single-arg base method.
                     * @param x Value.
                     * @returns Value.
                     */
                    h(x: number): number { return x; }
                }

                /** Exported leaf over unimported base with extra default parameters. */
                export class ExportedLeaf extends UnimportedBase {
                    /**
                     * Override with two extra defaults.
                     * @param x First value.
                     * @param y Second value.
                     * @param z Third value.
                     * @returns Sum.
                     */
                    h(x: number, y: number = 10, z: number = 20): number {
                        return x + y + z;
                    }
                }

                /** Base class with fixed-arity methods. */
                export class A {
                    /**
                     * Single-arg method.
                     * @param x Value.
                     * @returns Value.
                     */
                    m(x: number): number { return x; }
                    /**
                     * Trailing-alphabetical method to guard slot ordering.
                     * @param x Value.
                     * @returns Value.
                     */
                    z(x: number): number { return x; }
                }

                /** Subclass adding optional/rest parameters and an earlier-alphabetical method. */
                export class B extends A {
                    /**
                     * Earlier-alphabetical own method.
                     * @returns Constant.
                     */
                    a(): number { return 7; }
                    /**
                     * Override with default parameter.
                     * @param x Base value.
                     * @param y Optional addend.
                     * @returns Sum.
                     */
                    m(x: number, y: number = 10): number { return x + y; }
                    /**
                     * Override with rest parameter.
                     * @param x Base value.
                     * @param ys Extra values.
                     * @returns Encoded total.
                     */
                    z(x: number, ...ys: number[]): number {
                        return x * 100 + ys.length * 10 + ys.reduce((acc, v) => acc + v, 0);
                    }
                }

                /** Subclass in producer package inheriting B's convention-changing overrides. */
                export class D extends B {}

                /** Base guard class for runtime `T` descriptor checks. */
                export class GuardParent {
                    v: unknown = null;
                    /**
                     * Sets `v`.
                     * @param v Replacement value.
                     */
                    setV(v: unknown): void { this.v = v; }
                }

                /** Generic narrowed subclass enforcing `T`'s runtime descriptor. */
                export class GuardChild<T> extends GuardParent {
                    v: T;
                    /**
                     * Constructs `GuardChild`.
                     * @param v Initial value.
                     */
                    constructor(v: T) { super(); this.v = v; }
                    /**
                     * Reads `v` with narrowing check.
                     * @returns Guarded `T` value.
                     */
                    readV(): T { return this.v; }
                }

                /** Exported generic-method interface whose concrete subclass is never imported by the consumer. */
                export interface IGBase {
                    /**
                     * Validates `candidate` against `T`.
                     * @param sample Sample `T`.
                     * @param candidate Candidate value.
                     * @returns Checked `T`.
                     */
                    id<T>(sample: T, candidate: unknown): T;
                }

                /** Exported base class implementing `IGBase`. */
                export class GBase implements IGBase {
                    /**
                     * Validates `candidate` against `T`.
                     * @param sample Sample `T`.
                     * @param candidate Candidate value.
                     * @returns Checked `T`.
                     */
                    id<T>(sample: T, candidate: unknown): T {
                        const g = new GuardChild<T>(sample);
                        g.setV(candidate);
                        return g.readV();
                    }
                }

                /** Exported subclass overriding `id<T>` with an extra defaulted parameter. */
                export class GSub extends GBase {
                    /**
                     * Validates `candidate` against `T` with extra defaulted tag.
                     * @param sample Sample `T`.
                     * @param candidate Candidate value.
                     * @param tag Tag.
                     * @returns Checked `T`.
                     */
                    id<T>(sample: T, candidate: unknown, tag: string = "ok"): T {
                        if (tag.length === 0) throw new Error("empty tag");
                        const g = new GuardChild<T>(sample);
                        g.setV(candidate);
                        return g.readV();
                    }
                }

                /**
                 * Factory returning a `GSub` erased to `IGBase`.
                 * @returns Instance of `GSub` as `IGBase`.
                 */
                export function makeIG(): IGBase {
                    return new GSub();
                }

                /** Interface renamed to `toString(radix?: number)` in declaration metadata to test `${x}` / `String(x)`. */
                export interface IFmtOpt {
                    /**
                     * Formats with optional radix.
                     * @param radix Optional radix.
                     * @returns Formatted text.
                     */
                    fmtOpt(radix?: number): string;
                }

                class FmtOptImpl implements IFmtOpt {
                    fmtOpt(radix?: number): string {
                        return radix === undefined ? "opt:undef" : `opt:${radix}`;
                    }
                }

                /**
                 * Factory returning an `IFmtOpt` value with a runtime `toString(radix?: number)`.
                 * @returns `IFmtOpt` instance.
                 */
                export function makeFmtOpt(): IFmtOpt {
                    const inst = new FmtOptImpl();
                    (inst as unknown as { [k: string]: unknown })["toString"] =
                        (radix?: number): string => inst.fmtOpt(radix);
                    return inst;
                }

                /** Interface renamed to `toString(...args: readonly number[])` in declaration metadata. */
                export interface IFmtRest {
                    /**
                     * Formats with rest args.
                     * @param args Extra numbers.
                     * @returns Formatted text.
                     */
                    fmtRest(...args: readonly number[]): string;
                }

                class FmtRestImpl implements IFmtRest {
                    fmtRest(...args: readonly number[]): string {
                        return `rest:${args.length}`;
                    }
                }

                /**
                 * Factory returning an `IFmtRest` value with a runtime `toString(...args)`.
                 * @returns `IFmtRest` instance.
                 */
                export function makeFmtRest(): IFmtRest {
                    const inst = new FmtRestImpl();
                    (inst as unknown as { [k: string]: unknown })["toString"] =
                        (...args: readonly number[]): string => inst.fmtRest(...args);
                    return inst;
                }

                /** Interface renamed to `toString(radix = 10)` in declaration metadata. */
                export interface IFmtDef {
                    /**
                     * Formats with default radix.
                     * @param radix Radix.
                     * @returns Formatted text.
                     */
                    fmtDef(radix?: number): string;
                }

                class FmtDefImpl implements IFmtDef {
                    fmtDef(radix: number = 20): string {
                        return `def:${radix}`;
                    }
                }

                /**
                 * Factory returning an `IFmtDef` value whose runtime default `20` overrides `10`.
                 * @returns `IFmtDef` instance.
                 */
                export function makeFmtDef(): IFmtDef {
                    const inst = new FmtDefImpl();
                    (inst as unknown as { [k: string]: unknown })["toString"] =
                        (radix: number = 20): string => inst.fmtDef(radix);
                    return inst;
                }
            "#,
        }],
        &[],
    )
    .expect("compile override_dep package");

    let mut dep_decl = dep_pkg.declaration;
    for (iface_name, old_method, with_default) in [
        ("IFmtOpt", "fmtOpt", None),
        ("IFmtRest", "fmtRest", None),
        (
            "IFmtDef",
            "fmtDef",
            Some(submilli_engine::DefaultValue::Number(10.0)),
        ),
    ] {
        let sym = dep_decl
            .types
            .values_mut()
            .find(|s| s.name == iface_name)
            .expect("interface symbol");
        if let submilli_engine::TypeKind::Interface { methods, .. } = &mut sym.kind {
            let mut sig = methods.remove(old_method).expect("method sig");
            if let Some(def) = with_default {
                sig.params[0].default = Some(def);
            }
            methods.insert("toString".to_string(), sig);
        }
    }

    let consumer_source = r#"
        import { A, B, D, ExportedLeaf, makeFmtDef, makeFmtOpt, makeFmtRest, makeIG } from "@test/override_dep";

        class LocalInherit extends B {}

        class LocalOverride extends B {
            m(x: number, y: number = 20, z: number = 30): number {
                return super.m(x, y) + z;
            }
        }

        interface IA {
            m(x: number): number;
        }

        function main(): string {
            const b = new B();
            if ((b as A).m(1) !== 11) return "b-as-a-m";
            if (b.m(1, 2) !== 3) return "b-m-2";
            if (b.m(1) !== 11) return "b-m-1";
            if ((b as A).z(2) !== 200) return "b-as-a-z";
            if (b.z(2, 3, 4) !== 227) return "b-z-3";
            if (b.a() !== 7) return "b-a";

            const d = new D();
            if ((d as A).m(5) !== 15) return "d-as-a-m";
            if (d.m(5, 6) !== 11) return "d-m-2";

            const li = new LocalInherit();
            if ((li as A).m(4) !== 14) return "li-as-a-m";
            if ((li as A).z(3) !== 300) return "li-as-a-z";
            if (li.m(4, 5) !== 9) return "li-m-2";
            if (li.z(3, 1, 2) !== 323) return "li-z-3";

            const lo = new LocalOverride();
            if ((lo as A).m(1) !== 51) return "lo-as-a-m";
            if ((lo as B).m(1, 2) !== 33) return "lo-as-b-m-2";
            if ((lo as B).m(1) !== 51) return "lo-as-b-m-1";
            if (lo.m(1, 2, 3) !== 6) return "lo-m-3";

            const iaB: IA = b;
            const iaLo: IA = lo;
            if (iaB.m(8) !== 18) return "ia-b";
            if (iaLo.m(1) !== 51) return "ia-lo";

            const leaf = new ExportedLeaf();
            if (leaf.h(1) !== 31) return "leaf-1";
            if (leaf.h(1, 2, 3) !== 6) return "leaf-3";

            const ig = makeIG();
            if (ig.id<number>(0, 42) !== 42) return "ig-id-42";
            let igThrew = false;
            try {
                ig.id<number>(0, "bad");
            } catch (e) {
                igThrew = e instanceof TypeError;
            }
            if (!igThrew) return "ig-id-cast";

            const fmtOpt = makeFmtOpt();
            if (`${fmtOpt}` !== "opt:undef") return "interp-opt";
            if (String(fmtOpt) !== "opt:undef") return "string-opt";

            const fmtRest = makeFmtRest();
            if (`${fmtRest}` !== "rest:0") return "interp-rest";
            if (String(fmtRest) !== "rest:0") return "string-rest";

            const fmtDef = makeFmtDef();
            if (`${fmtDef}` !== "def:20") return "interp-def-override";
            if (String(fmtDef) !== "def:20") return "string-def-override";

            return "ok";
        }
    "#;

    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let compiled = submilli_engine::compile::compile_script_checked(
                consumer_source,
                "consumer.ts",
                FileId(0),
                &[&dep_decl],
                &[],
            )
            .expect("compile consumer script");

            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(compiled.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let dep_module = wasmtime::Module::new(&engine, &dep_pkg.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &dep_module,
                        declaration: &dep_decl,
                        type_info: &dep_pkg.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(output, "ok");
}

#[test]
fn variadic_tuple_reads_length_spread_for_of_and_casts() {
    let source = r#"
        function f<U extends number[]>(u: U): number {
            const uArr: number[] = u;
            const t: number[] = [...uArr];
            return t.length + t[0];
        }
        function g<U extends unknown[]>(u: U): unknown[] {
            const uArr: unknown[] = u;
            return ["a", ...uArr, true];
        }
        function optionalChain<U extends number[]>(u: U, present: boolean): string {
            const uArr: number[] = u;
            const t: (string | number | boolean)[] | undefined = present ? ["a", ...uArr, true] : undefined;
            const head: string | undefined = t?.[0] as string | undefined;
            const mid: number | boolean | undefined = t?.[1] as number | boolean | undefined;
            return `${head}:${mid}`;
        }
        function castCheck(x: unknown): string {
            const t = x as unknown[];
            return `${t[0]}:${t.length}:${t[t.length - 1]}`;
        }
        function castOptPrefix(x: unknown): number {
            const t = x as unknown[];
            return t.length;
        }
        function main(): string {
            const r1 = f([1, 2]);
            const r2 = g([10, 20]);
            const spread = [...r2];
            let count = 0;
            for (const _item of r2) {
                count = count + 1;
            }
            const opt = optionalChain([42], true);
            const c1 = castCheck(["ok", true]);
            const c2 = castCheck(["ok", 7, 8, true]);
            let rejected = 0;
            for (const bad of [["ok"] as unknown, [1, true] as unknown, ["ok", "nope", true] as unknown, ["ok", 1, "nope"] as unknown]) {
                try {
                    castCheck(bad);
                } catch (_e) {
                    rejected = rejected + 1;
                }
            }
            const optLen1 = castOptPrefix(["a"]);
            const optLen3 = castOptPrefix(["a", 1, true]);
            const optLenUndef = castOptPrefix(["a", undefined, true]);
            let optRejected = 0;
            for (const bad of [[] as unknown, ["a", "bad"] as unknown, ["a", 1, "bad"] as unknown]) {
                try {
                    castOptPrefix(bad);
                } catch (_e) {
                    optRejected = optRejected + 1;
                }
            }
            return `${r1}|${r2.length}|${r2[0]}|${r2[1]}|${r2[2]}|${r2[3]}|${spread.length}|${count}|${opt}|${c1}|${c2}|${rejected}|${optLen1}|${optLen3}|${optLenUndef}|${optRejected}`;
        }
    "#;
    let output = run(source, |ast| {
        let mut f_u_gp: Option<Type> = None;
        let mut g_u_gp: Option<Type> = None;
        let mut opt_u_gp: Option<Type> = None;
        for func in &ast.functions {
            if func.mangled_name.as_str() == "main#f" {
                f_u_gp = func.params.first().map(|p| p.ty.clone());
            } else if func.mangled_name.as_str() == "main#g" {
                g_u_gp = func.params.first().map(|p| p.ty.clone());
            } else if func.mangled_name.as_str() == "main#optionalChain" {
                opt_u_gp = func.params.first().map(|p| p.ty.clone());
            }
        }
        let f_u = f_u_gp.expect("f param U");
        let g_u = g_u_gp.expect("g param U");
        let opt_u = opt_u_gp.expect("optionalChain param U");

        let variadic_f = Type::Tuple(submilli_engine::TupleType {
            elements: vec![],
            optional: 0,
            variadic: Some(submilli_engine::Variadic {
                at: 0,
                ty: Box::new(f_u),
            }),
        });
        let variadic_g = Type::Tuple(submilli_engine::TupleType {
            elements: vec![Type::String, Type::Boolean],
            optional: 0,
            variadic: Some(submilli_engine::Variadic {
                at: 1,
                ty: Box::new(g_u),
            }),
        });
        let variadic_opt = Type::union(vec![
            Type::Tuple(submilli_engine::TupleType {
                elements: vec![Type::String, Type::Boolean],
                optional: 0,
                variadic: Some(submilli_engine::Variadic {
                    at: 1,
                    ty: Box::new(opt_u),
                }),
            }),
            Type::Undefined,
        ]);
        let variadic_cast = Type::Tuple(submilli_engine::TupleType {
            elements: vec![Type::String, Type::Boolean],
            optional: 0,
            variadic: Some(submilli_engine::Variadic {
                at: 1,
                ty: Box::new(Type::Array(Box::new(Type::Number))),
            }),
        });
        let variadic_opt_prefix_cast = Type::Tuple(submilli_engine::TupleType {
            elements: vec![
                Type::String,
                Type::union(vec![Type::Number, Type::Undefined]),
            ],
            optional: 1,
            variadic: Some(submilli_engine::Variadic {
                at: 2,
                ty: Box::new(Type::Array(Box::new(Type::Boolean))),
            }),
        });

        let mut retyped_f = 0;
        let mut retyped_opt = 0;
        let mut retyped_cast = 0;
        let func_bodies: Vec<(String, submilli_engine::StmtId)> = ast
            .functions
            .iter()
            .map(|f| (f.mangled_name.as_str().to_string(), f.body))
            .collect();
        for func in &mut ast.functions {
            if func.mangled_name.as_str() == "main#g" {
                func.return_type = variadic_g.clone();
            }
        }
        for (name, body_id) in func_bodies {
            let stmts = match &ast.try_stmt(body_id).unwrap().kind {
                TypedStmtKind::Block(stmts) => stmts.clone(),
                _ => continue,
            };
            if name == "main#f" {
                for stmt_id in stmts {
                    let init_id = match &mut ast.try_stmt_mut(stmt_id).unwrap().kind {
                        TypedStmtKind::Const {
                            name, ty, value, ..
                        } if name.name == "t" => {
                            *ty = variadic_f.clone();
                            retyped_f += 1;
                            Some(*value)
                        }
                        _ => None,
                    };
                    if let Some(init_id) = init_id {
                        ast.try_expr_mut(init_id).unwrap().ty = variadic_f.clone();
                    }
                }
            } else if name == "main#g" {
                for stmt_id in stmts {
                    if let TypedStmtKind::Return(Some(expr_id)) =
                        &ast.try_stmt(stmt_id).unwrap().kind
                    {
                        let expr_id = *expr_id;
                        ast.try_expr_mut(expr_id).unwrap().ty = variadic_g.clone();
                    }
                }
            } else if name == "main#optionalChain" {
                for stmt_id in stmts {
                    let init_id = match &mut ast.try_stmt_mut(stmt_id).unwrap().kind {
                        TypedStmtKind::Const {
                            name, ty, value, ..
                        } if name.name == "t" => {
                            *ty = variadic_opt.clone();
                            retyped_opt += 1;
                            Some(*value)
                        }
                        _ => None,
                    };
                    if let Some(init_id) = init_id {
                        ast.try_expr_mut(init_id).unwrap().ty = variadic_opt.clone();
                    }
                }
            } else if name == "main#castCheck" {
                for stmt_id in stmts {
                    let init_id = match &mut ast.try_stmt_mut(stmt_id).unwrap().kind {
                        TypedStmtKind::Const {
                            name, ty, value, ..
                        } if name.name == "t" => {
                            *ty = variadic_cast.clone();
                            Some(*value)
                        }
                        _ => None,
                    };
                    if let Some(init_id) = init_id {
                        let init_expr = ast.try_expr_mut(init_id).unwrap();
                        init_expr.ty = variadic_cast.clone();
                        if let TypedExprKind::Cast {
                            target_ty, check, ..
                        } = &mut init_expr.kind
                        {
                            *target_ty = variadic_cast.clone();
                            *check = Some(Box::new(variadic_cast.clone()));
                            retyped_cast += 1;
                        }
                    }
                }
            } else if name == "main#castOptPrefix" {
                for stmt_id in stmts {
                    let init_id = match &mut ast.try_stmt_mut(stmt_id).unwrap().kind {
                        TypedStmtKind::Const {
                            name, ty, value, ..
                        } if name.name == "t" => {
                            *ty = variadic_opt_prefix_cast.clone();
                            Some(*value)
                        }
                        _ => None,
                    };
                    if let Some(init_id) = init_id {
                        let init_expr = ast.try_expr_mut(init_id).unwrap();
                        init_expr.ty = variadic_opt_prefix_cast.clone();
                        if let TypedExprKind::Cast {
                            target_ty, check, ..
                        } = &mut init_expr.kind
                        {
                            *target_ty = variadic_opt_prefix_cast.clone();
                            *check = Some(Box::new(variadic_opt_prefix_cast.clone()));
                            retyped_cast += 1;
                        }
                    }
                }
            }
        }
        // Update variable references inside `f`, `optionalChain`, and `castCheck` to carry the variadic tuple type.
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr_mut(id).unwrap();
            if let TypedExprKind::LocalRef { ident, .. } = &expr.kind
                && ident.name == "t"
            {
                if matches!(expr.ty, Type::Array(ref elem) if **elem == Type::Number) {
                    expr.ty = variadic_f.clone();
                } else if matches!(expr.ty, Type::Array(ref elem) if **elem == Type::Unknown) {
                    expr.ty = variadic_cast.clone();
                } else if matches!(expr.ty, Type::Union(_)) {
                    expr.ty = variadic_opt.clone();
                }
            }
        }
        assert_eq!(retyped_f, 1);
        assert_eq!(retyped_opt, 1);
        assert_eq!(retyped_cast, 2);
    });
    assert_eq!(
        output,
        "3|4|a|10|20|true|4|4|a:42|ok:2:true|ok:4:true|4|1|3|3|3"
    );
}

#[test]
fn sub_2432_rest_tuple_union_and_intersection_at_equal_arity() {
    let source = r#"
        function k4(a: number, ...args: number[]): number {
            return a + args[0] * 10 + args.length * 100;
        }
        function fOpt(...args: (number | string | undefined)[]): number {
            return args.length;
        }
        function fUnion(...xs: (number | string)[]): string {
            return String(xs.length) + xs[0];
        }
        function fInter(...xs: number[]): string {
            return String(xs.length);
        }
        function applyTwo(f: (a: number, b: number) => number): number {
            return f(1, 2);
        }
        function main(): string {
            const r1 = applyTwo(k4);
            const h: (a: number) => number = fOpt;
            const r2 = h(9);
            const g1: (a: number) => string = fUnion;
            const r3 = g1(7);
            const g2: (a: number) => string = fInter;
            const r4 = g2(1);
            return `${r1}|${r2}|${r3}|${r4}`;
        }
    "#;
    let tuple_one = Type::Tuple(submilli_engine::TupleType {
        elements: vec![Type::Number],
        optional: 0,
        variadic: None,
    });
    let tuple_opt = Type::Tuple(submilli_engine::TupleType {
        elements: vec![
            Type::Number,
            Type::union(vec![Type::String, Type::Undefined]),
        ],
        optional: 1,
        variadic: None,
    });
    let tuple_union = Type::Union(vec![
        tuple_one.clone(),
        Type::Tuple(submilli_engine::TupleType {
            elements: vec![Type::String, Type::String],
            optional: 0,
            variadic: None,
        }),
    ]);
    let arr_intersection = Type::Intersection(vec![
        Type::Array(Box::new(Type::Number)),
        Type::Object {
            fields: std::collections::BTreeMap::from([(
                "tag".to_string(),
                submilli_engine::ObjectField::optional(Type::Number),
            )]),
            index: None,
            more_indexes: Vec::new(),
        },
    ]);
    let output = run(source, move |ast| {
        let mut retyped = 0;
        for func in &mut ast.functions {
            match func.mangled_name.as_str() {
                "main#k4" => {
                    func.params[1].ty = tuple_one.clone();
                    retyped += 1;
                }
                "main#fOpt" => {
                    func.params[0].ty = tuple_opt.clone();
                    retyped += 1;
                }
                "main#fUnion" => {
                    func.params[0].ty = tuple_union.clone();
                    retyped += 1;
                }
                "main#fInter" => {
                    func.params[0].ty = arr_intersection.clone();
                    retyped += 1;
                }
                _ => {}
            }
        }
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr_mut(id).unwrap();
            if let TypedExprKind::FunctionRef { mangled, .. } = &expr.kind
                && let Type::Function { params, .. } = &mut expr.ty
            {
                match mangled.as_str() {
                    "main#k4" => params[1] = tuple_one.clone(),
                    "main#fOpt" => params[0] = tuple_opt.clone(),
                    "main#fUnion" => params[0] = tuple_union.clone(),
                    "main#fInter" => params[0] = arr_intersection.clone(),
                    _ => {}
                }
            }
        }
        assert_eq!(retyped, 4);
    });
    assert_eq!(output, "121|1|17|1");
}

/// The aliases stand for what [`tagged_type`] gives them.
#[test]
fn a_function_satisfies_an_intersection_with_optional_properties() {
    let source = r#"
        type Tagged = (x: number) => number;
        type Labelled = (x: number) => number;
        type Whole = { stand_in: 1 };
        type Refined = { stand_in: 1 };
        type Deep = { nested?: Nested };
        type Nested = string | Nested[];
        type Unread = Nested;
        type Part = { tag?: 1 };

        function isPart(x: Part | number): boolean { return typeof x !== "number"; }
        function called(u: unknown): string {
            try {
                const t = (u as Record<string, Tagged>).d;
                return t === undefined ? "none" : String(t(5));
            } catch (e) { return "threw"; }
        }
        function calledLabelled(u: unknown): string {
            try {
                const t = (u as Record<string, Labelled>).d;
                return t === undefined ? "none" : String(t(5));
            } catch (e) { return "threw"; }
        }
        function whole<T>(u: unknown): string {
            try { return typeof (u as Whole); } catch (e) { return "threw"; }
        }
        function refined<T>(u: unknown): string {
            try { return typeof (u as Refined); } catch (e) { return "threw"; }
        }
        function deep<T>(u: unknown): string {
            try { return typeof (u as Deep); } catch (e) { return "threw"; }
        }
        function unused<T>(): string { return "unused"; }
        function main(): string {
            // Has the module test `{ tag?: 1 }` itself, which rejects a function.
            isPart({});
            const double = (x: number): number => x * 2;
            const good = Object.assign((x: number): number => x * 2, { tag: 1 });
            const bad = Object.assign((x: number): number => x * 2, { tag: 2 });
            const object = { tag: 1 };
            return [
                [double, good, bad, object].map((d: unknown) => called({ d })).join(),
                [double, good, bad, object].map((d: unknown) => calledLabelled({ d })).join(),
                [double, good, bad, object].map((d: unknown) => whole<Tagged>(d)).join(),
                [double, good, bad, object].map((d: unknown) => whole<Labelled>(d)).join(),
                [double, good, bad, object].map((d: unknown) => refined<unknown>(d)).join(),
                [double, good, bad, object].map((d: unknown) => refined<string>(d)).join(),
                [double, { nested: ["a"] }, { nested: 1 }].map((d: unknown) => deep<unknown>(d)).join(),
                unused<Unread>(),
            ].join(" | ");
        }
    "#;
    let output = run(source, |ast| {
        // A call's callee has the type of the function it calls.
        let callees: Vec<_> = ast
            .expr_ids()
            .unwrap()
            .filter_map(|id| match ast.try_expr(id).unwrap().kind {
                TypedExprKind::CallClosure { callee, .. } => Some(callee),
                _ => None,
            })
            .collect();
        let mut representation_tests = Vec::new();
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr_mut(id).unwrap();
            if !callees.contains(&id) {
                expr.ty = replace_tagged_types(&expr.ty);
            }
            match &mut expr.kind {
                TypedExprKind::Cast {
                    target_ty, check, ..
                } => {
                    // A front end may leave a recursive object type to its
                    // representation test.
                    if let Type::Alias { name, ty, .. } = &*target_ty
                        && name == "Deep"
                    {
                        representation_tests.push(ty.lowered().clone());
                    }
                    *target_ty = replace_tagged_types(target_ty);
                    if let Some(check) = check {
                        **check = replace_tagged_types(check);
                    }
                }
                TypedExprKind::GenericCall { type_args, .. } => {
                    for arg in type_args {
                        *arg = replace_tagged_types(arg);
                    }
                }
                _ => {}
            }
        }
        for ty in representation_tests {
            ast.runtime_type_tests
                .insert(ty, submilli_engine::FieldNarrowingTest::Representation);
        }
    });
    assert_eq!(
        output,
        "10,10,threw,threw | threw,10,threw,threw | \
         function,function,threw,threw | threw,function,threw,threw | \
         function,function,threw,object | threw,threw,threw,threw | \
         function,object,threw | unused"
    );
}

fn replace_tagged_types(ty: &Type) -> Type {
    if let Type::Alias { name, ty: body, .. } = ty
        && let Some(tagged) = tagged_type(name, body)
    {
        return tagged;
    }
    submilli_engine::type_size::map_children_infallible(ty, replace_tagged_types)
}

/// `Tagged` is its body `& { tag?: 1 }`, `Labelled` its body `& { tag: 1 }`,
/// `Unread` is a function type `& { unread?: <its body> }`, a property nothing
/// else names, `Whole` is `T`, `Refined` is `T & { tag?: 1 }`
/// and `Deep` is `T &` its body.
fn tagged_type(alias: &str, body: &Type) -> Option<Type> {
    let type_param = || Type::TypeVar("T".into());
    let one = Type::NumberLiteral(submilli_engine::types::LiteralF64(1.0));
    let optional = submilli_engine::ObjectField::optional(one.clone());
    let (base, name, field) = match alias {
        "Tagged" => (body.clone(), "tag", optional),
        "Labelled" => (
            body.clone(),
            "tag",
            submilli_engine::ObjectField::required(one),
        ),
        "Unread" => {
            let function = Type::Function {
                generics: Default::default(),
                params: Vec::new(),
                optional: 0,
                has_rest: false,
                ret: Box::new(Type::Number),
                predicate: None,
            };
            (
                function,
                "unread",
                submilli_engine::ObjectField::optional(body.clone()),
            )
        }
        "Whole" => return Some(type_param()),
        "Deep" => return Some(Type::intersection(vec![type_param(), body.clone()])),
        "Refined" => (type_param(), "tag", optional),
        _ => return None,
    };
    Some(Type::intersection(vec![
        base,
        Type::Object {
            fields: std::collections::BTreeMap::from([(name.to_string(), field)]),
            index: None,
            more_indexes: Vec::new(),
        },
    ]))
}

#[test]
fn sub_2436_closure_with_signature_optional_but_unmarked_param() {
    let source = r#"
        function call(f: (s: number) => string): string { return f(1); }
        type A = { f: (s: readonly string[]) => string };
        type B = { f: (s: readonly string[], n?: number) => string };
        function run(v: A | B): string { return v.f(["x"]); }
        function main(): string {
            const g: (s: number, n?: number) => string = (s, n) => "x" + (n === undefined ? "u" : n);
            const b: B = { f: (s, n) => s[0] + (n === undefined ? "u" : n) };
            return call(g) + "|" + run(b);
        }
    "#;
    let output = run(source, |ast| {
        // Simulate an alternate front end that leaves `TypedParam.optional = false`
        // while keeping `optional: 1` on the closure's `Type::Function`.
        let mut cleared = 0;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr_mut(id).unwrap();
            if let TypedExprKind::Closure { params, .. } = &mut expr.kind
                && params.len() == 2
            {
                params[1].optional = false;
                params[1].default = None;
                cleared += 1;
            }
        }
        assert_eq!(cleared, 2);
    });
    assert_eq!(output, "xu|xu");
}

#[test]
fn sub_2456_for_of_intersection_and_erased_mapped_bounds() {
    let source = r#"
        function walkArrIntersection(xs: number[]): number {
            let n = 0;
            for (const _v of xs) n += 1;
            return n;
        }
        function walkGenericArr<T>(xs: T[]): number {
            let n = 0;
            for (const _v of xs) n += 1;
            return n;
        }
        function walkReadonlySet(xs: Set<number>): number {
            let sum = 0;
            for (const v of xs) sum += v;
            return sum;
        }
        function walkReadonlyMap(xs: Map<string, number>): number {
            let sum = 0;
            for (const [, v] of xs) sum += v;
            return sum;
        }
        function walkRequiredString(xs: string): string {
            let out = "";
            for (const ch of xs) out = ch + out;
            return out;
        }
        function walkTaggedSet(xs: Set<number>): number {
            let sum = 0;
            for (const v of xs) sum += v;
            return sum;
        }
        function walkTaggedMap(xs: Map<string, number>): number {
            let sum = 0;
            for (const [, v] of xs) sum += v;
            return sum;
        }
        function walkTaggedIterator(it: Iterator<number>): number {
            let sum = 0;
            for (const v of it) sum += v;
            return sum;
        }
        function walkIterAndIterable(xs: Set<number>): number {
            let sum = 0;
            for (const v of xs) sum += v;
            return sum;
        }
        function main(): string {
            const a = walkArrIntersection([10, 20]);
            const b = walkGenericArr([1, 2, 3]);
            const c = walkReadonlySet(new Set([1, 2]));
            const d = walkReadonlyMap(new Map([["a", 1], ["b", 2]]));
            const e = walkRequiredString("abc");
            const f = walkTaggedSet(new Set([4, 5]));
            const g = walkTaggedMap(new Map([["x", 2], ["y", 3]]));
            const h = walkTaggedIterator([6, 7].values());
            const i = walkIterAndIterable(new Set([8, 9]));
            return `${a}|${b}|${c}|${d}|${e}|${f}|${g}|${h}|${i}`;
        }
    "#;
    let arr_inter = Type::Intersection(vec![
        Type::Array(Box::new(Type::Number)),
        Type::Array(Box::new(Type::String)),
    ]);
    let generic_inter = Type::Intersection(vec![
        Type::TypeVar("T".to_string()),
        Type::Array(Box::new(Type::Unknown)),
    ]);
    let tag_obj = Type::Object {
        fields: std::collections::BTreeMap::from([(
            "tag".to_string(),
            submilli_engine::ObjectField::optional(Type::Number),
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let tagged_set = Type::Intersection(vec![
        Type::prelude_interface("Set", vec![Type::Number]),
        tag_obj.clone(),
    ]);
    let tagged_map = Type::Intersection(vec![
        Type::prelude_interface("Map", vec![Type::String, Type::Number]),
        tag_obj.clone(),
    ]);
    let tagged_iterator = Type::Intersection(vec![
        Type::prelude_interface("Iterator", vec![Type::Number]),
        tag_obj,
    ]);
    let iter_and_iterable = Type::Intersection(vec![
        Type::prelude_interface("Iterator", vec![Type::Number]),
        Type::prelude_interface("Iterable", vec![Type::Number]),
    ]);
    let mapped_erased = |target: Type| Type::Mapped {
        key: "K".to_string(),
        constraint: Box::new(Type::KeyOf(Box::new(target.clone()))),
        name: None,
        template: Box::new(Type::IndexedAccess {
            object: Box::new(target),
            index: Box::new(Type::TypeVar("K".to_string())),
        }),
        readonly: submilli_engine::types::MappedModifier::Add,
        optional: submilli_engine::types::MappedModifier::Keep,
    };
    let readonly_set = mapped_erased(Type::prelude_interface("Set", vec![Type::Number]));
    let readonly_map = mapped_erased(Type::prelude_interface(
        "Map",
        vec![Type::String, Type::Number],
    ));
    let required_str = mapped_erased(Type::String);

    let output = run(source, move |ast| {
        let mut rewritten = 0;
        let targets = [
            ("main#walkArrIntersection", arr_inter),
            ("main#walkGenericArr", generic_inter),
            ("main#walkReadonlySet", readonly_set),
            ("main#walkReadonlyMap", readonly_map),
            ("main#walkRequiredString", required_str),
            ("main#walkTaggedSet", tagged_set),
            ("main#walkTaggedMap", tagged_map),
            ("main#walkTaggedIterator", tagged_iterator),
            ("main#walkIterAndIterable", iter_and_iterable),
        ];
        for (fn_name, new_ty) in targets {
            let body = ast
                .functions
                .iter_mut()
                .find(|f| f.mangled_name.as_str() == fn_name)
                .map(|f| {
                    f.params[0].ty = new_ty.clone();
                    f.body
                })
                .unwrap();
            let stmts = match &ast.try_stmt(body).unwrap().kind {
                TypedStmtKind::Block(stmts) => stmts.clone(),
                _ => panic!("expected block"),
            };
            for stmt_id in stmts {
                let iter_expr = match &mut ast.try_stmt_mut(stmt_id).unwrap().kind {
                    TypedStmtKind::ForOf { iter, kind, .. } => {
                        *kind = if fn_name == "main#walkTaggedIterator" {
                            submilli_engine::ForOfKind::Iterator
                        } else {
                            submilli_engine::ForOfKind::Iterable
                        };
                        Some(*iter)
                    }
                    _ => None,
                };
                if let Some(iter_id) = iter_expr {
                    ast.try_expr_mut(iter_id).unwrap().ty = new_ty.clone();
                    rewritten += 1;
                }
            }
        }
        assert_eq!(rewritten, 9);
    });
    assert_eq!(output, "2|3|3|3|cba|9|5|13|17");
}

#[test]
fn sub_2459_switch_unboxed_discriminant_with_mismatched_literal_cases() {
    let source = r#"
        enum NumEnum { A = 1, B = 2 }
        function onNumber(x: number): number {
            switch (x) {
                case 5: return 10;
                default: return 2;
            }
        }
        function onBoolean(b: boolean): number {
            switch (b) {
                case true: return 11;
                default: return 3;
            }
        }
        function onEnum(e: NumEnum): number {
            switch (e) {
                case NumEnum.A: return 12;
                default: return 4;
            }
        }
        function onString(s: string): number {
            switch (s) {
                case "ok": return 13;
                default: return 5;
            }
        }
        function main(): string {
            return [
                onNumber(1),
                onNumber(5),
                onBoolean(false),
                onBoolean(true),
                onEnum(NumEnum.B),
                onEnum(NumEnum.A),
                onString("no"),
                onString("ok"),
            ].join("|");
        }
    "#;
    let output = run(source, |ast| {
        let mut injected = 0;
        for func in ast.functions.clone() {
            let extra_cases: Vec<submilli_engine::TypedSwitchValue> =
                match func.mangled_name.as_str() {
                    "main#onNumber" | "main#onEnum" => vec![
                        submilli_engine::TypedSwitchValue::Null { span: func.span },
                        submilli_engine::TypedSwitchValue::Undefined { span: func.span },
                        submilli_engine::TypedSwitchValue::String {
                            value: "1".to_string(),
                            span: func.span,
                        },
                        submilli_engine::TypedSwitchValue::Boolean {
                            value: true,
                            span: func.span,
                        },
                    ],
                    "main#onBoolean" => vec![
                        submilli_engine::TypedSwitchValue::Null { span: func.span },
                        submilli_engine::TypedSwitchValue::Undefined { span: func.span },
                        submilli_engine::TypedSwitchValue::Number {
                            value: 1.0,
                            span: func.span,
                        },
                        submilli_engine::TypedSwitchValue::String {
                            value: "a".to_string(),
                            span: func.span,
                        },
                    ],
                    "main#onString" => vec![
                        submilli_engine::TypedSwitchValue::Null { span: func.span },
                        submilli_engine::TypedSwitchValue::Undefined { span: func.span },
                        submilli_engine::TypedSwitchValue::Number {
                            value: 1.0,
                            span: func.span,
                        },
                        submilli_engine::TypedSwitchValue::Boolean {
                            value: true,
                            span: func.span,
                        },
                    ],
                    _ => continue,
                };
            let stmts = match &ast.try_stmt(func.body).unwrap().kind {
                TypedStmtKind::Block(stmts) => stmts.clone(),
                _ => continue,
            };
            let bad_val = ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::Number(99.0),
                    span: func.span,
                    ty: Type::Number,
                })
                .unwrap();
            let bad_ret = ast
                .try_push_stmt(submilli_engine::TypedStmt {
                    kind: TypedStmtKind::Return(Some(bad_val)),
                    span: func.span,
                })
                .unwrap();
            for stmt_id in stmts {
                if let TypedStmtKind::Switch { cases, .. } =
                    &mut ast.try_stmt_mut(stmt_id).unwrap().kind
                {
                    cases.insert(
                        0,
                        submilli_engine::TypedSwitchCase {
                            values: extra_cases.clone(),
                            body: bad_ret,
                            span: func.span,
                        },
                    );
                    injected += 1;
                }
            }
        }
        assert_eq!(injected, 4);
    });
    assert_eq!(output, "2|10|3|11|4|12|5|13");
}

#[test]
fn sub_2432_overloaded_rest_interface_trial_rollback_and_optional_chain() {
    use std::collections::BTreeMap;
    use submilli_engine::{
        Dispatch, GenericParameters, MethodOverload, MethodSig, PackageDeclaration, Param, Span,
        TypeKind, TypeSymbol,
    };

    let mut dep = PackageDeclaration::with_package("@test/overloads");
    let make_param = |name: &str, ty: Type, rest: bool| Param {
        name: name.into(),
        ty,
        optional: false,
        default: None,
        rest,
    };
    dep.types.insert(
        "OverloadedFailRest".into(),
        TypeSymbol {
            name: "OverloadedFailRest".into(),
            mangled_name: submilli_engine::mangle::package_symbol(
                "@test/overloads",
                "OverloadedFailRest",
            ),
            declaration_span: Span::at(FileId(0)),
            kind: TypeKind::Interface {
                extends: vec![],
                generics: GenericParameters::default(),
                methods: BTreeMap::from([(
                    "f".into(),
                    MethodSig {
                        generics: GenericParameters::default(),
                        params: vec![
                            make_param("a", Type::String, false),
                            make_param("r", Type::Array(Box::new(Type::String)), true),
                        ],
                        ret: Type::Number,
                        predicate: None,
                        optional: false,
                        overloads: vec![MethodOverload {
                            generics: GenericParameters::default(),
                            params: vec![
                                make_param("a", Type::Number, false),
                                make_param("b", Type::Number, false),
                            ],
                            ret: Type::Number,
                            predicate: None,
                        }],
                        doc: None,
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    },
                )]),
                properties: BTreeMap::new(),
                index: None,
                more_indexes: vec![],
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: None,
            },
            type_only: false,
        },
    );
    dep.types.insert(
        "OptionalOverloadedRest".into(),
        TypeSymbol {
            name: "OptionalOverloadedRest".into(),
            mangled_name: submilli_engine::mangle::package_symbol(
                "@test/overloads",
                "OptionalOverloadedRest",
            ),
            declaration_span: Span::at(FileId(0)),
            kind: TypeKind::Interface {
                extends: vec![],
                generics: GenericParameters::default(),
                methods: BTreeMap::from([(
                    "f".into(),
                    MethodSig {
                        generics: GenericParameters::default(),
                        params: vec![],
                        ret: Type::Number,
                        predicate: None,
                        optional: true,
                        overloads: vec![
                            MethodOverload {
                                generics: GenericParameters::default(),
                                params: vec![make_param("a", Type::String, false)],
                                ret: Type::Number,
                                predicate: None,
                            },
                            MethodOverload {
                                generics: GenericParameters::default(),
                                params: vec![
                                    make_param("a", Type::Number, false),
                                    make_param("r", Type::Array(Box::new(Type::Number)), true),
                                ],
                                ret: Type::Number,
                                predicate: None,
                            },
                        ],
                        doc: None,
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    },
                )]),
                properties: BTreeMap::new(),
                index: None,
                more_indexes: vec![],
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: None,
            },
            type_only: false,
        },
    );

    let source = r#"
        import type { OverloadedFailRest, OptionalOverloadedRest } from "@test/overloads";

        function callOptionalChain(v: OverloadedFailRest | undefined): number | undefined {
            return v?.f("x", "a", "b");
        }

        function callDoubleOptional(v: OptionalOverloadedRest | undefined): number | undefined {
            return v?.f?.(1, 2, 3);
        }

        function main(): string {
            const o: OverloadedFailRest = {
                f: (a: string | number, ...r: (string | number)[]): number =>
                    typeof a === "number" ? a + r.length * 100 + (r[0] as number) : r.length,
            };
            const opt: OptionalOverloadedRest = {
                f: (a?: string | number, ...r: number[]): number =>
                    typeof a === "number" ? a + r.length * 100 + (r.length > 0 ? r[0] : 0) : 7,
            };
            let spreadRuns = 0;
            function emptyArgs(): Parameters<() => void> {
                spreadRuns += 1;
                return [];
            }
            const zeroRes = opt.f?.(...emptyArgs());
            return [
                o.f(1, 2),
                o.f("x", "a", "b"),
                callOptionalChain(o),
                opt.f?.(1, 2, 3),
                callDoubleOptional(opt),
                zeroRes,
                spreadRuns,
            ].join("|");
        }
    "#;

    let compiled = submilli_engine::compile::compile_script_checked(
        source,
        "overloaded-rest.ts",
        FileId(0),
        &[&dep],
        &[],
    )
    .expect("overloaded rest interface script compiles");
    let output = pollster::block_on(RuntimeConfig::default().run_compiled(&compiled))
        .expect("overloaded rest interface script runs")
        .value
        .expect("main returns string");
    assert_eq!(output, "103|2|2|203|203|7|1");
}

// `super.m(...)` of a method with type parameters of its own passes the call's
// type arguments as the body's `$types` environment, so the body's run-time
// check of `U` sees them. The engine front end rejects the call and a cast to
// `U`, so the test supplies both nodes in place of markers.
fn super_parse(type_arg: Type) -> String {
    let source = r#"
        function castMarker(value: unknown): unknown { return value; }
        function superParseMarker(value: unknown): unknown { return value; }
        class A {
            parse<U>(value: unknown): unknown { return castMarker(value); }
        }
        class B extends A {
            run(): unknown { return superParseMarker(5); }
        }
        function main(): string {
            try {
                return String(new B().run());
            } catch (e: TypeError) {
                return e.message.indexOf("expected U") >= 0 ? "mismatch" : e.message;
            }
        }
    "#;
    run(source, move |ast| {
        let mut replaced = 0;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr(id).unwrap().clone();
            let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
                continue;
            };
            match mangled.as_str() {
                "main#castMarker" => {
                    ast.try_expr_mut(id).unwrap().kind = TypedExprKind::Cast {
                        value: args[0],
                        target_ty: Type::TypeVar("U".into()),
                        check: Some(Box::new(Type::TypeVar("U".into()))),
                    };
                }
                "main#superParseMarker" => {
                    ast.try_expr_mut(id).unwrap().kind = TypedExprKind::SuperMethodCall {
                        owner: submilli_engine::mangle::package_symbol("main", "A"),
                        name: Ident {
                            name: "parse".into(),
                            span: expr.span,
                        },
                        args: args.clone(),
                        type_args: vec![type_arg.clone()],
                    };
                }
                _ => continue,
            }
            replaced += 1;
        }
        assert_eq!(replaced, 2);
    })
}

#[test]
fn super_method_call_passes_the_methods_type_arguments() {
    assert_eq!(super_parse(Type::Number), "5");
    assert_eq!(super_parse(Type::String), "mismatch");
}

/// Replace each call of a `…Marker()` named in `classes` with a `ClassValue` of
/// that class, and each `constructMarker…(c, args…)` with `new c(args…)`: a
/// construct through the value, as an alternate front end lowers `new c(…)` of
/// a `c: typeof C`.
fn class_value_markers(
    ast: &mut TypedAst,
    classes: &[(&str, submilli_engine::MangledName)],
) -> usize {
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        let TypedExprKind::Call { mangled, args, .. } = &expr.kind else {
            continue;
        };
        if mangled.as_str().starts_with("main#constructMarker") {
            let constructor_args = args[1..].to_vec();
            let authored = constructor_args
                .iter()
                .map(|arg| TypedArrayElement::Value(*arg))
                .collect();
            ast.try_expr_mut(id).unwrap().kind = TypedExprKind::MethodCall {
                receiver: args[0],
                iface: submilli_engine::mangle::prelude("Object"),
                member: submilli_engine::Member::ConstructSignature(expr.span),
                args: constructor_args,
                type_predicate: None,
                private_name: None,
            };
            ast.record_authored_arguments(expr.span, authored);
            replaced += 1;
            continue;
        }
        if let Some((_, class)) = classes
            .iter()
            .find(|(marker, _)| mangled.as_str() == format!("main#{marker}"))
        {
            ast.try_expr_mut(id).unwrap().kind = TypedExprKind::ClassValue {
                class: class.clone(),
            };
            replaced += 1;
        }
    }
    replaced
}

#[test]
fn a_class_value_behaves_as_a_constructor() {
    // A class read as a value is a function: `typeof`, its string form, JSON,
    // a call without `new`, and one value per class.
    let source = r#"
        class Box {
            v: number;
            constructor(v: number) { this.v = v; }
        }
        function mapMarker(): unknown { return 0; }
        function boxMarker(): unknown { return 0; }
        function main(): string {
            const m = mapMarker();
            const parts: string[] = [typeof m, String(m), JSON.stringify([m, 1])];
            parts.push(String(m === mapMarker()), String(m === boxMarker()), String(boxMarker()));
            try {
                (m as () => unknown)();
                parts.push("no throw");
            } catch (e) {
                parts.push(e instanceof TypeError ? e.message : "other");
            }
            return parts.join("|");
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            let classes = [
                ("mapMarker", submilli_engine::mangle::prelude("Map")),
                (
                    "boxMarker",
                    submilli_engine::mangle::package_symbol("main", "Box"),
                ),
            ];
            assert_eq!(class_value_markers(ast, &classes), 4);
        }),
        "function|function Map() { [native code] }|[null,1]|true|false|function Box() { [native code] }|Class constructor Map cannot be invoked without 'new'"
    );
}

#[test]
fn new_through_a_class_value_constructs_the_class() {
    // `new c(arg)` of a class value: a built-in class, a script class, a
    // generic script class, and a script subclass of a built-in.
    let source = r#"
        class Box {
            v: number;
            constructor(v: number) { this.v = v; }
        }
        class Holder<T> {
            item: T;
            constructor(item: T) { this.item = item; }
        }
        class Tally extends Map<string, number> {
            hits: number = 0;
        }
        function mapMarker(): unknown { return 0; }
        function boxMarker(): unknown { return 0; }
        function holderMarker(): unknown { return 0; }
        function tallyMarker(): unknown { return 0; }
        function constructMarker(c: unknown, arg: unknown): unknown { return c; }
        function main(): string {
            const parts: string[] = [];
            const m = constructMarker(mapMarker(), [["a", 1]]);
            if (m instanceof Map) parts.push(String(m.get("a")), String(m.size));
            const b = constructMarker(boxMarker(), 7);
            if (b instanceof Box) parts.push(String(b.v));
            const h = constructMarker(holderMarker(), "x");
            if (h instanceof Holder) parts.push(String(h.item));
            const t = constructMarker(tallyMarker(), [["k", 2]]);
            if (t instanceof Tally) {
                parts.push(String(t.get("k")), String(t.hits), String(t instanceof Map));
            }
            return parts.join(",");
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            let main = |name| submilli_engine::mangle::package_symbol("main", name);
            let classes = [
                ("mapMarker", submilli_engine::mangle::prelude("Map")),
                ("boxMarker", main("Box")),
                ("holderMarker", main("Holder")),
                ("tallyMarker", main("Tally")),
            ];
            assert_eq!(class_value_markers(ast, &classes), 8);
        }),
        "1,1,7,x,2,0,true"
    );
}

#[test]
fn new_through_a_class_value_is_an_edge_to_its_constructor() {
    // Capability analysis follows `new` through a class value to the class's
    // constructor, instead of recording a dynamic constructor target.
    let source = r#"
        class Box {
            v: number;
            constructor(v: number) { this.v = v; }
        }
        function boxMarker(): unknown { return 0; }
        function constructMarker(c: unknown, arg: unknown): unknown { return c; }
        function make(): unknown {
            return constructMarker(boxMarker(), 1);
        }
        function main(): void {
            make();
        }
    "#;
    let (mut ast, diagnostics) =
        submilli_engine::compile::typecheck_to_typed_ast(source, FileId(0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let box_class = submilli_engine::mangle::package_symbol("main", "Box");
    assert_eq!(
        class_value_markers(&mut ast, &[("boxMarker", box_class.clone())]),
        2
    );
    let (sources, _) = submilli_engine::Sources::single("class-value.ts", source).unwrap();
    let (prelude, host, internal) =
        submilli_engine::runtime::prelude::cached_runtime_package_declarations();
    let declaration = submilli_engine::PackageDeclaration::with_package("main");
    let authority = submilli_engine::authority::analyse(
        &declaration,
        &ast,
        &sources,
        prelude.iter().chain(host).chain(internal),
    )
    .unwrap();
    let make_edges: Vec<_> = authority
        .edges
        .iter()
        .filter(|edge| edge.caller == "main#make")
        .collect();
    assert!(
        make_edges.iter().all(|edge| !edge.unresolved),
        "{make_edges:?}"
    );
    let constructor = submilli_engine::mangle::extend(&box_class, "constructor");
    assert!(
        make_edges
            .iter()
            .any(|edge| edge.target.as_deref() == Some(constructor.as_str())),
        "{make_edges:?}"
    );
}

#[test]
fn new_through_a_host_class_value_resolves_as_new_does() {
    // `new` through a value of a host class resolves as `new Map()` does,
    // rather than as a dynamic constructor target.
    let source = r#"
        function mapMarker(): unknown { return 0; }
        function constructMarker(c: unknown): unknown { return c; }
        function viaValue(): unknown {
            return constructMarker(mapMarker());
        }
        function direct(): unknown {
            return new Map<string, number>();
        }
        function main(): void {
            viaValue();
            direct();
        }
    "#;
    let (mut ast, diagnostics) =
        submilli_engine::compile::typecheck_to_typed_ast(source, FileId(0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let map_class = submilli_engine::mangle::prelude("Map");
    assert_eq!(
        class_value_markers(&mut ast, &[("mapMarker", map_class)]),
        2
    );
    let (sources, _) = submilli_engine::Sources::single("class-value.ts", source).unwrap();
    let (prelude, host, internal) =
        submilli_engine::runtime::prelude::cached_runtime_package_declarations();
    let declaration = submilli_engine::PackageDeclaration::with_package("main");
    let authority = submilli_engine::authority::analyse(
        &declaration,
        &ast,
        &sources,
        prelude.iter().chain(host).chain(internal),
    )
    .unwrap();
    let edges = |caller: &str| -> Vec<(Option<String>, bool, Option<String>)> {
        authority
            .edges
            .iter()
            .filter(|edge| edge.caller == caller)
            .map(|edge| (edge.target.clone(), edge.unresolved, edge.reason.clone()))
            .collect()
    };
    assert_eq!(edges("main#viaValue"), edges("main#direct"));
    assert!(
        edges("main#viaValue")
            .iter()
            .all(|(_, _, reason)| reason.as_deref() != Some("dynamic constructor target")),
        "{:?}",
        edges("main#viaValue")
    );
}

#[test]
fn new_through_a_class_value_applies_constructor_defaults_and_rest() {
    // A construct through the value is a dynamic call: the constructor's
    // defaults fill omitted arguments and its rest parameter packs the others.
    let source = r#"
        class Counter {
            n: number;
            constructor(n: number = 3) { this.n = n; }
        }
        class Sum {
            total: number;
            constructor(...xs: number[]) {
                let total = 0;
                for (const x of xs) total = total + x;
                this.total = total;
            }
        }
        function counterMarker(): unknown { return 0; }
        function sumMarker(): unknown { return 0; }
        function constructMarker0(c: unknown): unknown { return c; }
        function constructMarker2(c: unknown, a: unknown, b: unknown): unknown { return c; }
        function main(): string {
            const parts: string[] = [];
            const c = constructMarker0(counterMarker());
            if (c instanceof Counter) parts.push(String(c.n));
            const s = constructMarker2(sumMarker(), 2, 5);
            if (s instanceof Sum) parts.push(String(s.total));
            const empty = constructMarker0(sumMarker());
            if (empty instanceof Sum) parts.push(String(empty.total));
            return parts.join(",");
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            let main = |name| submilli_engine::mangle::package_symbol("main", name);
            let classes = [
                ("counterMarker", main("Counter")),
                ("sumMarker", main("Sum")),
            ];
            assert_eq!(class_value_markers(ast, &classes), 6);
        }),
        "3,7,0"
    );
}

/// Typecheck `source`, apply `prepare`, and generate code against the runtime
/// packages and `dependencies`, without running it.
fn codegen_only(
    source: &str,
    dependencies: Vec<submilli_engine::PackageDeclaration>,
    prepare: impl FnOnce(&mut TypedAst) + Send + 'static,
) -> Result<(), String> {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (mut ast, diagnostics) =
                submilli_engine::compile::typecheck_to_typed_ast(&source, FileId(0));
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            prepare(&mut ast);
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let all = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(&dependencies)
                .collect::<Vec<_>>();
            submilli_engine::codegen::codegen_with_type_info(
                &source,
                "typed-values.ts",
                FileId(0),
                &ast,
                &all,
            )
            .map(|_| ())
            .map_err(|failure| format!("{failure:?}"))
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn new_through_a_class_value_fills_optional_inherited_and_property_parameters() {
    let source = r#"
        class Opt {
            n: number | undefined;
            constructor(n?: number) { this.n = n; }
        }
        class Props {
            constructor(public x: number = 5, public y: string = "d") {}
        }
        class Base {
            n: number;
            constructor(n: number = 3) { this.n = n; }
        }
        class Derived extends Base {}
        class Mixed {
            a: number;
            rest: number[];
            constructor(a: number = 1, ...rest: number[]) { this.a = a; this.rest = rest; }
        }
        function optMarker(): unknown { return 0; }
        function propsMarker(): unknown { return 0; }
        function derivedMarker(): unknown { return 0; }
        function mixedMarker(): unknown { return 0; }
        function mapMarker(): unknown { return 0; }
        function setMarker(): unknown { return 0; }
        function constructMarker0(c: unknown): unknown { return c; }
        function constructMarker1(c: unknown, a: unknown): unknown { return c; }
        function constructMarker3(c: unknown, a: unknown, b: unknown, d: unknown): unknown { return c; }
        function main(): string {
            const parts: string[] = [];
            const o = constructMarker0(optMarker());
            if (o instanceof Opt) parts.push(String(o.n));
            const p = constructMarker0(propsMarker());
            if (p instanceof Props) parts.push(String(p.x) + p.y);
            const d = constructMarker0(derivedMarker());
            if (d instanceof Derived) parts.push(String(d.n));
            const m3 = constructMarker3(mixedMarker(), 7, 8, 9);
            if (m3 instanceof Mixed) parts.push(String(m3.a) + ":" + m3.rest.join("+"));
            const u = constructMarker1(mixedMarker(), undefined);
            if (u instanceof Mixed) parts.push(String(u.a));
            const map = constructMarker0(mapMarker());
            if (map instanceof Map) parts.push(String(map.size));
            const set = constructMarker1(setMarker(), null);
            if (set instanceof Set) parts.push(String(set.size));
            return parts.join(",");
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            let main = |name| submilli_engine::mangle::package_symbol("main", name);
            let classes = [
                ("optMarker", main("Opt")),
                ("propsMarker", main("Props")),
                ("derivedMarker", main("Derived")),
                ("mixedMarker", main("Mixed")),
                ("mapMarker", submilli_engine::mangle::prelude("Map")),
                ("setMarker", submilli_engine::mangle::prelude("Set")),
            ];
            assert_eq!(class_value_markers(ast, &classes), 14);
        }),
        "undefined,5d,3,7:8+9,1,0,0"
    );
}

#[test]
fn a_class_value_read_before_its_declaration_throws() {
    let source = r#"
        function cMarker(): unknown { return 0; }
        function early(): string {
            try {
                const v = cMarker();
                return typeof v;
            } catch (e) {
                return e instanceof ReferenceError ? e.message : "other";
            }
        }
        const before: string = early();
        class C { n: number = 1; }
        function main(): string { return before + "|" + typeof cMarker(); }
    "#;
    assert_eq!(
        run(source, |ast| {
            let classes = [(
                "cMarker",
                submilli_engine::mangle::package_symbol("main", "C"),
            )];
            assert_eq!(class_value_markers(ast, &classes), 2);
        }),
        "Cannot access 'C' before initialization|function"
    );
}

/// `source` run twice: `main` constructs through `{construct}` once as a class
/// value of `class` (the `valueMarker` call) and once with `direct`. For the
/// value, the test stands in for a front end that records the class's
/// instance field guards (the `ClassValue` contract): it takes those the
/// engine typechecker records for `direct`.
fn value_and_direct(source: &str, class: &str, direct: &str) -> (String, String) {
    let direct_source = source.replace("{construct}", direct);
    let class = submilli_engine::mangle::package_symbol("main", class);
    let (direct_ast, diagnostics) =
        submilli_engine::compile::typecheck_to_typed_ast(&direct_source, FileId(0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let guards: Vec<_> = direct_ast
        .runtime_field_guards
        .iter()
        .filter(|(ty, _)| {
            matches!(ty, Type::ClassRef { mangled, args, .. } if *mangled == class && args.is_empty())
        })
        .map(|(ty, guards)| (ty.clone(), guards.clone()))
        .collect();
    let type_tests = direct_ast.runtime_type_tests.clone();
    let through_value = source.replace("{construct}", "constructMarker0(valueMarker())");
    let through_value = run(&through_value, move |ast| {
        assert_eq!(class_value_markers(ast, &[("valueMarker", class)]), 2);
        ast.runtime_field_guards.extend(guards);
        for (ty, test) in type_tests {
            ast.runtime_type_tests.entry(ty).or_insert(test);
        }
    });
    let direct = run(&direct_source, |_| {});
    (through_value, direct)
}

const VALUE_MARKERS: &str = r#"
    function valueMarker(): unknown { return 0; }
    function constructMarker0(c: unknown): unknown { return c; }
"#;

#[test]
fn new_through_a_class_value_binds_the_type_arguments_its_extends_clauses_fix() {
    // `NumChild` fixes `T` to `number` for both generic ancestors, so a
    // construct through its value guards their fields as `new NumChild()`
    // does, rather than with poisoned descriptors (which reject the `5`).
    let source = format!(
        "{VALUE_MARKERS}{}",
        r#"
        class GenericBase<T> {
            value: T | string | null = null;
            reset(value: T | string | null): void { this.value = value; }
        }
        class GenericChild<T> extends GenericBase<T> {
            value: T | null = null;
            read(): T | null { return this.value; }
        }
        class NumChild extends GenericChild<number> {}
        function main(): string {
            const x: unknown = {construct};
            if (!(x instanceof GenericChild)) return "not a child";
            x.reset(5);
            return String(x.read());
        }
    "#
    );
    let (through_value, direct) = value_and_direct(&source, "NumChild", "new NumChild()");
    assert_eq!(through_value, "5");
    assert_eq!(through_value, direct);
}

#[test]
fn new_through_a_class_value_poisons_only_the_arguments_it_leaves_open() {
    // `C<U>` fixes `Mid`'s `T` to `number` and leaves `U` open: a value binds
    // `T`, so a `number` passes `T`'s check, and poisons `U`.
    let source = format!(
        "{VALUE_MARKERS}{}",
        r#"
        class Base<T, U> {
            value: T | string | null = null;
            other: U | string | null = null;
            reset(v: T | string | null): void { this.value = v; }
            resetOther(v: U | string | null): void { this.other = v; }
        }
        class Mid<T, U> extends Base<T, U> {
            value: T | null = null;
            other: U | null = null;
            read(): string { return String(this.value); }
            readOther(): string { return String(this.other); }
        }
        class C<U> extends Mid<number, U> {}
        function main(): string {
            const x: unknown = {construct};
            if (!(x instanceof Mid)) return "not a Mid";
            const parts: string[] = [];
            x.reset(5);
            parts.push(x.read());
            try {
                x.resetOther(true);
                parts.push(x.readOther());
            } catch (e) {
                parts.push(e instanceof TypeError ? "TypeError" : "other");
            }
            return parts.join(" ");
        }
    "#
    );
    let (through_value, direct) = value_and_direct(&source, "C", "new C<boolean>()");
    // A poisoned `U` fails its check only where the front end records the
    // guards of `C` without arguments, which the engine typechecker can't.
    assert!(through_value.starts_with("5 "), "{through_value}");
    assert_eq!(direct, "5 true");
}

#[test]
fn new_through_a_class_value_binds_structured_arguments_down_a_chain() {
    let source = format!(
        "{VALUE_MARKERS}{}",
        r#"
        class Holder<T> {
            item: T | string | null = null;
            put(v: T | string | null): void { this.item = v; }
        }
        class Narrow<T> extends Holder<T> {
            item: T | null = null;
            get(): T | null { return this.item; }
        }
        class Lists<X> extends Narrow<X[]> {}
        class Words extends Lists<string> {}
        function main(): string {
            const x: unknown = {construct};
            if (!(x instanceof Narrow)) return "not a Narrow";
            const parts: string[] = [];
            x.put(["a", "b"]);
            parts.push(String(x.get()));
            try {
                x.put([1]);
                parts.push(String(x.get()));
            } catch (e) {
                parts.push(e instanceof TypeError ? "TypeError" : "other");
            }
            return parts.join(" ");
        }
    "#
    );
    let (through_value, direct) = value_and_direct(&source, "Words", "new Words()");
    assert_eq!(through_value, direct);
    assert!(through_value.starts_with("a,b "), "{through_value}");
}

#[test]
fn a_class_value_compiles_the_tests_of_the_arguments_its_rows_fix() {
    // Nothing else in the module names `qq` or tests a `Map`: the rows'
    // descriptors bring their names and classes in themselves.
    let source = format!(
        "{VALUE_MARKERS}{}",
        r#"
        class Base<T> {
            b: T | string | null = null;
        }
        class Shaped extends Base<{ qq: number }> {}
        class Mapped extends Base<Map<string, number>> {}
        function shapedMarker(): unknown { return 0; }
        function main(): string {
            const shaped: unknown = constructMarker0(valueMarker());
            const mapped: unknown = constructMarker0(shapedMarker());
            return String(shaped instanceof Base) + " " + String(mapped instanceof Base);
        }
    "#
    );
    let main = |name| submilli_engine::mangle::package_symbol("main", name);
    let (shaped, mapped) = (main("Shaped"), main("Mapped"));
    assert_eq!(
        run(&source, move |ast| {
            let classes = [("valueMarker", shaped), ("shapedMarker", mapped)];
            assert_eq!(class_value_markers(ast, &classes), 4);
        }),
        "true true"
    );
}

#[test]
fn new_through_a_class_value_follows_reordered_type_parameters() {
    // `Mid` passes its parameters to `Base` in another order and leaves the
    // first open: the fixed ones still land on `Base`'s right parameters.
    let source = format!(
        "{VALUE_MARKERS}{}",
        r#"
        class Base<T, U, V> {
            t: T | string | null = null;
            v: V | string | null = null;
            setT(x: T | string | null): void { this.t = x; }
            setV(x: V | string | null): void { this.v = x; }
        }
        class Narrow<T, U, V> extends Base<T, U, V> {
            t: T | null = null;
            v: V | null = null;
            readT(): string { return String(this.t); }
            readV(): string { return String(this.v); }
        }
        class Mid<V, U, T> extends Narrow<T, U, V> {}
        class Leaf<Z> extends Mid<Z, boolean, number> {}
        function main(): string {
            const x: unknown = {construct};
            if (!(x instanceof Narrow)) return "not a Narrow";
            x.setT(5);
            return x.readT();
        }
    "#
    );
    let (through_value, direct) = value_and_direct(&source, "Leaf", "new Leaf<string>()");
    assert_eq!(through_value, "5");
    assert_eq!(through_value, direct);
}

#[test]
fn a_class_value_of_an_imported_guarded_class_compiles() {
    // The class's rows bind descriptors, which are guard closures, though
    // nothing else in the module mentions one.
    let lib = submilli_engine::compile::compile_package(
        "lib",
        submilli_engine::ModulePath::from("lib"),
        &[submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: r#"
                export class Base<T> {
                    v: T | string | null = null;
                    set(v: T | string | null): void { this.v = v; }
                }
                export class Fixed extends Base<number> {
                    v: number | null = null;
                }
            "#,
        }],
        &[],
    )
    .expect("lib compiles");
    let class = lib
        .declaration
        .types
        .values()
        .find(|symbol| symbol.name == "Fixed")
        .map(|symbol| symbol.mangled_name.clone())
        .expect("exported class");
    let source = r#"
        function fixedMarker(): unknown { return 0; }
        function main(): string {
            const constructors: unknown[] = [fixedMarker()];
            return String(constructors.length);
        }
    "#;
    codegen_only(source, vec![lib.declaration], move |ast| {
        assert_eq!(class_value_markers(ast, &[("fixedMarker", class)]), 1);
    })
    .expect("the rows' descriptors have their closure type");
}

#[test]
fn a_class_value_of_an_imported_class_with_an_unexported_ancestor_compiles() {
    let lib = submilli_engine::compile::compile_package(
        "lib",
        submilli_engine::ModulePath::from("lib"),
        &[submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: r#"
                class Hidden { n: number = 1; }
                export class Pub extends Hidden { m: number = 2; }
            "#,
        }],
        &[],
    )
    .expect("lib compiles");
    let class = lib
        .declaration
        .types
        .values()
        .find(|symbol| symbol.name == "Pub")
        .map(|symbol| symbol.mangled_name.clone())
        .expect("exported class");
    let source = r#"
        function pubMarker(): unknown { return 0; }
        function main(): string { return typeof pubMarker(); }
    "#;
    codegen_only(source, vec![lib.declaration], move |ast| {
        assert_eq!(class_value_markers(ast, &[("pubMarker", class)]), 1);
    })
    .expect("the ancestor is in the package's runtime types");
}

#[test]
fn a_class_value_typed_other_than_an_object_is_an_internal_failure() {
    // The contract types a class value `unknown` or as an interface; any
    // other type is a front-end bug, reported at compile time, not a trap.
    let source = r#"
        class C { n: number = 1; }
        function cMarker(): string { return ""; }
        function main(): string { return cMarker(); }
    "#;
    let failure = codegen_only(source, Vec::new(), |ast| {
        let classes = [(
            "cMarker",
            submilli_engine::mangle::package_symbol("main", "C"),
        )];
        assert_eq!(class_value_markers(ast, &classes), 1);
    })
    .expect_err("a string-typed class value is rejected");
    assert!(
        failure.contains("typed `unknown` or as an interface"),
        "{failure}"
    );
}

/// `source` with each private name of `names` (`#x`) spelled as the engine
/// front end takes it: a `private` member `pn_x`. [`give_private_names`]
/// turns the tree back.
fn spell_private_names(source: &str, names: &[&str]) -> String {
    let mut source = source.to_string();
    for name in names {
        for (from, to) in [
            (
                format!("static #{name}"),
                format!("private static pn_{name}"),
            ),
            (format!(".#{name}"), format!(".pn_{name}")),
            (format!("get #{name}("), format!("private get pn_{name}(")),
            (format!("set #{name}("), format!("private set pn_{name}(")),
            (format!("  #{name}("), format!("  private pn_{name}(")),
            (format!("  #{name}<"), format!("  private pn_{name}<")),
            (format!("  #{name}:"), format!("  private pn_{name}:")),
        ] {
            source = source.replace(&from, &to);
        }
    }
    source
}

/// The private name `#x` spelled `name`: `pn_x` from [`spell_private_names`],
/// or `pnb_x`, a subclass's redeclaration a test spells by hand. `None` for
/// another name.
fn restored_private_name(name: &str) -> Option<String> {
    let rest = name
        .strip_prefix("pn_")
        .or_else(|| name.strip_prefix("pnb_"))?;
    Some(format!("#{rest}"))
}

/// Gives each member and access spelled as [`restored_private_name`] reads
/// back its private name `#x`, as a front end that takes them writes it. As
/// the contract asks, the class checks in `runtime_class_fields` leave the
/// private names out. An access names the class whose body holds it: in these
/// single-module sources with no nested classes, the last class declared
/// before it. Returns how many declarations and accesses it changed.
fn give_private_names(ast: &mut TypedAst) -> (usize, usize) {
    fn restore_name(name: &mut Ident) -> bool {
        let Some(private) = restored_private_name(&name.name) else {
            return false;
        };
        name.name = private;
        true
    }
    for shape in ast.runtime_class_fields.values_mut() {
        if let Type::Object { fields, .. } = shape {
            fields.retain(|name, _| restored_private_name(name).is_none());
        }
    }
    let mut classes: Vec<(u32, submilli_engine::MangledName)> = ast
        .types
        .iter()
        .filter_map(|decl| match decl {
            submilli_engine::TypedTypeDecl::Class(class) => {
                Some((class.name.span.start, class.mangled_name.clone()))
            }
            _ => None,
        })
        .collect();
    classes.sort();
    let enclosing_class = |name: &Ident| {
        classes
            .iter()
            .rev()
            .find(|(start, _)| *start <= name.span.start)
            .map(|(_, class)| class.clone())
    };
    let restore_access =
        |name: &mut Ident| restore_name(name).then(|| enclosing_class(name)).flatten();
    let mut declarations = 0;
    for decl in &mut ast.types {
        let submilli_engine::TypedTypeDecl::Class(class) = decl else {
            continue;
        };
        for field in &mut class.fields {
            field.private_name = restore_name(&mut field.name);
            declarations += usize::from(field.private_name);
        }
        for method in &mut class.methods {
            method.private_name = restore_name(&mut method.name);
            declarations += usize::from(method.private_name);
        }
        for accessor in &mut class.accessors {
            let (submilli_engine::TypedClassAccessor::Getter {
                name, private_name, ..
            }
            | submilli_engine::TypedClassAccessor::Setter {
                name, private_name, ..
            }) = accessor;
            *private_name = restore_name(name);
            declarations += usize::from(*private_name);
        }
    }
    let mut accesses = 0;
    for id in ast.expr_ids().unwrap() {
        match &mut ast.try_expr_mut(id).unwrap().kind {
            TypedExprKind::FieldAccess {
                name, private_name, ..
            }
            | TypedExprKind::MethodCall {
                member: submilli_engine::Member::Named(name),
                private_name,
                ..
            }
            | TypedExprKind::GenericMethodCall {
                member: submilli_engine::Member::Named(name),
                private_name,
                ..
            }
            | TypedExprKind::PostfixUnary {
                target:
                    submilli_engine::PostfixTarget::Field {
                        name, private_name, ..
                    },
                ..
            } => {
                *private_name = restore_access(name);
                accesses += usize::from(private_name.is_some());
            }
            _ => {}
        }
    }
    for id in ast.stmt_ids().unwrap() {
        if let TypedStmtKind::AssignField {
            name, private_name, ..
        } = &mut ast.try_stmt_mut(id).unwrap().kind
        {
            *private_name = restore_access(name);
            accesses += usize::from(private_name.is_some());
        }
    }
    (declarations, accesses)
}

#[test]
fn private_names_are_members_of_their_class_alone() {
    // The output is Node's for the TypeScript source (tsc 5.9.3 `--strict`,
    // target ES2022), which prints `main()`'s result.
    let source = spell_private_names(
        include_str!("typed_value_sources/private-names.ts"),
        &[
            "m",
            "x",
            "count",
            "doubled",
            "id",
            "start",
            "fn",
            "y",
            "n",
            "g",
            "opt",
            "def",
            "rest",
            "same",
            "tagged",
            "taggedRest",
        ],
    )
    .replace("console.log(main());", "");
    // `Redeclares` redeclares its base's private names, which the engine
    // front end would take for the base's `private` members under one
    // spelling; it gets its own (`pnb_`). It is followed by `Calls`.
    let (before, rest) = source.split_once("class Redeclares").unwrap();
    let (redeclares, after) = rest.split_once("class Calls").unwrap();
    let source = format!(
        "{before}class Redeclares{}class Calls{after}",
        redeclares.replace("pn_", "pnb_")
    );
    assert_eq!(
        run(&source, |ast| {
            assert_eq!(give_private_names(ast), (23, 42));
        }),
        "110|220|10|11|12|50|25|25|-1|e3|#count,label|#count=7,label=c|#count,label|\
         {\"#count\":7,\"label\":\"c\"}|{\"#count\":7,\"label\":\"c\"}|\
         {\"#count\":7,\"label\":\"c\"}|true|7||{}|34||110|{\"#x\":5}|111,5,222|\
         109,101,102,102,103,4,a105,b103,9,2,3,true5"
    );
}

/// Gives each static field spelled `pn_x` back its private name `#x`, with its
/// global and every use of it, and turns each `isDefined(C.pn_x)` into the
/// contract's test of whether the field is defined. Returns how many fields,
/// uses and tests it changed.
fn give_private_static_fields(ast: &mut TypedAst) -> (usize, usize, usize) {
    let mut globals = std::collections::BTreeMap::new();
    for decl in &mut ast.types {
        let submilli_engine::TypedTypeDecl::Class(class) = decl else {
            continue;
        };
        class.static_fields = std::mem::take(&mut class.static_fields)
            .into_iter()
            .map(|(name, mut field)| {
                let Some(private) = restored_private_name(&name) else {
                    return (name, field);
                };
                field.private_name = true;
                globals.insert(
                    submilli_engine::mangle::static_member(&class.mangled_name, &name),
                    submilli_engine::mangle::static_member(&class.mangled_name, &private),
                );
                (private, field)
            })
            .collect();
    }
    for global in &mut ast.globals {
        if let Some(private) = globals.get(&global.mangled_name) {
            global.mangled_name = private.clone();
        }
    }
    let (mut uses, mut tests) = (0, 0);
    let mut rename = |mangled: &mut submilli_engine::MangledName| {
        if let Some(private) = globals.get(mangled) {
            *mangled = private.clone();
            uses += 1;
        }
    };
    for id in ast.stmt_ids().unwrap() {
        if let TypedStmtKind::AssignGlobal { mangled, .. } = &mut ast.try_stmt_mut(id).unwrap().kind
        {
            rename(mangled);
        }
    }
    for id in ast.expr_ids().unwrap() {
        if let TypedExprKind::GlobalRef { mangled, .. }
        | TypedExprKind::PostfixUnary {
            target: submilli_engine::PostfixTarget::Global { mangled, .. },
            ..
        } = &mut ast.try_expr_mut(id).unwrap().kind
        {
            rename(mangled);
        }
    }
    for id in ast.expr_ids().unwrap() {
        let TypedExprKind::Call { mangled, args, .. } = &ast.try_expr(id).unwrap().kind else {
            continue;
        };
        if mangled.as_str() != "main#isDefined" {
            continue;
        }
        let TypedExprKind::GlobalRef { mangled, .. } = &ast.try_expr(args[0]).unwrap().kind else {
            panic!("`isDefined` takes a static field");
        };
        let mangled = mangled.clone();
        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::PrivateStaticDefined { mangled };
        tests += 1;
    }
    (globals.len(), uses, tests)
}

#[test]
fn a_private_static_field_is_undefined_until_its_initializer_runs() {
    // Node's results for the same classes with `#s` and `#s in Counted`
    // (tsc 6.0.3 `--strict`, target ES2022), but for `Counted.open`, a public
    // static: JavaScript reads `undefined` there.
    let source = r#"
        function isDefined(field: unknown): boolean { return true; }
        function countedMarker(): unknown { return 0; }
        function attempt(run: () => number): string {
            try { return String(run()); } catch (e) {
                if (e instanceof TypeError) return "TypeError: " + e.message;
                if (e instanceof ReferenceError) return "ReferenceError: " + e.message;
                return "other";
            }
        }
        let notes = 0;
        function noted(value: number): number { notes += 1; return value; }
        class First {
            private static pn_s: number = 40;
            static probe(): boolean { return isDefined(First.pn_s); }
            static peek(): number { return First.pn_s; }
        }
        class Counted {
            static read: string = attempt(() => Counted.peek());
            static written: string = attempt(() => Counted.put());
            static compound: string = attempt(() => Counted.add());
            static postfix: string = attempt(() => Counted.bump());
            static public: string = attempt(() => Counted.open);
            static early: boolean = Counted.probe(countedMarker());
            private static pn_s: number = 1;
            static late: boolean = Counted.probe(countedMarker());
            static other: boolean = Counted.probe({});
            static unsetEarly: boolean = Counted.hasUnset();
            private static pn_u: number | undefined = undefined;
            static unsetLate: boolean = Counted.hasUnset();
            static hasUnset(): boolean { return isDefined(Counted.pn_u); }
            static open: number = 2;
            static peek(): number { return Counted.pn_s; }
            static put(): number { Counted.pn_s = noted(5); return Counted.pn_s; }
            static add(): number { Counted.pn_s += 5; return Counted.pn_s; }
            static bump(): number { return Counted.pn_s++; }
            static probe(o: unknown): boolean { return o === countedMarker() && isDefined(Counted.pn_s); }
        }
        function main(): string {
            return [
                Counted.read, Counted.written, Counted.compound, Counted.postfix, Counted.public,
                `${notes} ${Counted.early} ${Counted.late} ${Counted.other} ${First.probe()} ${First.peek()}`,
                `${Counted.unsetEarly} ${Counted.unsetLate}`,
                `${Counted.bump()} ${Counted.add()} ${Counted.put()} ${Counted.peek()}`,
            ].join("\n");
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            assert_eq!(give_private_static_fields(ast), (3, 14, 3));
            assert_eq!(
                class_value_markers(
                    ast,
                    &[(
                        "countedMarker",
                        submilli_engine::mangle::package_symbol("main", "Counted")
                    )]
                ),
                3
            );
        }),
        "TypeError: Cannot read private member #s from an object whose class did not declare it\n\
         TypeError: Cannot write private member #s to an object whose class did not declare it\n\
         TypeError: Cannot read private member #s from an object whose class did not declare it\n\
         TypeError: Cannot read private member #s from an object whose class did not declare it\n\
         ReferenceError: Cannot access 'Counted' before initialization\n\
         1 false true false true 40\n\
         false true\n\
         1 7 5 5"
    );
}

/// The engine front end, with [`give_private_names`] applied to each package
/// it checks: the tree and the package's declaration.
struct PrivateNamesFrontEnd;

impl submilli_engine::FrontEnd for PrivateNamesFrontEnd {
    fn parse_script(&self, source: String, file: FileId) -> Box<dyn submilli_engine::ParsedScript> {
        submilli_engine::EngineFrontEnd.parse_script(source, file)
    }

    fn check_package(
        &self,
        request: &submilli_engine::PackageRequest<'_>,
    ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
        let mut checked = submilli_engine::EngineFrontEnd.check_package(request)?;
        give_private_names(&mut checked.typed_ast);
        give_declaration_private_names(&mut checked.declaration);
        Ok(checked)
    }
}

/// [`give_private_names`] for a package's declaration: its exported classes
/// and the hidden ones a subclass elsewhere is laid out from.
fn give_declaration_private_names(declaration: &mut submilli_engine::PackageDeclaration) {
    fn restore_keys<T>(
        map: &mut std::collections::BTreeMap<String, T>,
        mut flag: impl FnMut(&mut T),
    ) {
        *map = std::mem::take(map)
            .into_iter()
            .map(|(name, mut value)| match restored_private_name(&name) {
                Some(private) => {
                    flag(&mut value);
                    (private, value)
                }
                None => (name, value),
            })
            .collect();
    }
    let classes = declaration
        .types
        .values_mut()
        .chain(declaration.runtime_types.values_mut());
    for symbol in classes {
        let submilli_engine::TypeKind::Class {
            fields,
            methods,
            method_visibility,
            statics,
            static_visibility,
            static_fields,
            accessors,
            ..
        } = &mut symbol.kind
        else {
            continue;
        };
        restore_keys(fields, |field| field.private_name = true);
        restore_keys(static_fields, |field| field.private_name = true);
        restore_keys(methods, |method| method.private_name = true);
        restore_keys(statics, |method| method.private_name = true);
        restore_keys(method_visibility, |_| {});
        restore_keys(static_visibility, |_| {});
        for accessor in accessors {
            let (submilli_engine::AccessorSig::Getter {
                name, private_name, ..
            }
            | submilli_engine::AccessorSig::Setter {
                name, private_name, ..
            }) = accessor;
            if let Some(private) = restored_private_name(name) {
                *name = private;
                *private_name = true;
            }
        }
    }
}

/// The package `name` of the single module `source`, compiled through
/// [`PrivateNamesFrontEnd`].
fn compile_private_names_package(name: &str, source: &str) -> submilli_engine::CompiledPackage {
    let modules = [submilli_engine::compile::PackageSourceModule {
        path: submilli_engine::ModulePath::from("lib"),
        source,
    }];
    let stdlib = submilli_engine::Stdlib::core().package_declarations();
    let stdlib: Vec<_> = stdlib.iter().collect();
    let sources = submilli_engine::compile::package_sources(&modules).unwrap();
    let package_modules = submilli_engine::compile::package_modules(&sources);
    let runtime = submilli_engine::runtime_declarations();
    let config = std::collections::BTreeMap::new();
    submilli_engine::compile::compile_package_request(
        &PrivateNamesFrontEnd,
        &submilli_engine::PackageRequest {
            name,
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib,
            dependencies: &[],
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .expect("compile the package")
}

/// Runs the script `source` against `package`, with [`give_private_names`]
/// applied to the script's tree, which must change `expected` declarations
/// and accesses. The engine front end checks the script against `check_against`,
/// codegen and the runtime get the package's own declaration. Returns what
/// `main` gives.
fn run_with_private_names_package(
    package: submilli_engine::CompiledPackage,
    check_against: submilli_engine::PackageDeclaration,
    source: String,
    expected: (usize, usize),
) -> String {
    std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib: Vec<_> = stdlib.iter().collect();
            let dependencies = [&check_against];
            let mut request = submilli_engine::script_request(&stdlib);
            request.dependencies = &dependencies;
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                source.clone(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;
            assert_eq!(give_private_names(&mut ast), expected);
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(std::iter::once(&package.declaration))
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                &source,
                "private-names.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();
            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let package_module = wasmtime::Module::new(&engine, &package.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &package_module,
                        declaration: &package.declaration,
                        type_info: &package.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn private_names_cross_a_package_boundary() {
    let package = compile_private_names_package(
        "@test/private",
        &spell_private_names(
            r#"
            /** A base class with private names. */
            export class Base {
              #secret: number = 1;
              static #instances: number = 0;
              label: string = "base";
              #m(): number {
                return 10;
              }
              get #twice(): number {
                return this.#secret * 2;
              }
              /** The private members' sum. */
              reveal(): number {
                return this.#m() + this.#secret + this.#twice;
              }
              /** Adds one to the secret. */
              bump(): void {
                this.#secret += 1;
              }
            }
            "#,
            &["secret", "m", "twice", "instances"],
        ),
    );

    let rendered = submilli_engine::packages::render_declarations(&package.declaration);
    assert!(!rendered.contains('#'), "{rendered}");
    assert!(rendered.contains("reveal(): number;"), "{rendered}");
    let d_ts = submilli_engine::packages::render_packages_d_ts(&[&package.declaration], &[]);
    assert!(d_ts.contains("#private;"), "{d_ts}");
    assert!(!d_ts.contains("#secret"), "{d_ts}");
    assert!(d_ts.contains("reveal(): number;"), "{d_ts}");

    // A subclass in another package declares its own `#secret` and `#m`,
    // which are other members than the base's. A checked read of a `Base`
    // validates its fields, which leave the private ones out.
    let source = spell_private_names(
        r#"
        import { Base } from "@test/private";
        class Sub extends Base {
          #secret: number = 100;
          #m(): number {
            return 1000;
          }
          mine(): number {
            return this.#m() + this.#secret;
          }
        }
        function main(): string {
          const s = new Sub();
          s.bump();
          const byKey: Record<string, Base> = { k: s };
          return [
            String(s.reveal()),
            String(s.mine()),
            Object.keys(s).join(","),
            JSON.stringify(s),
            String(byKey["k"].reveal()),
          ].join("|");
        }
        "#,
        &["secret", "m"],
    );
    // Node: `16|1100|label|{"label":"base"}|16`.
    let checked = package.declaration.clone();
    assert_eq!(
        run_with_private_names_package(package, checked, source, (2, 2)),
        "16|1100|label|{\"label\":\"base\"}|16"
    );
}

#[test]
fn private_names_of_an_unexported_base_cross_a_package_boundary() {
    // `Hidden` is in the package's runtime types only, which a consumer lays
    // out `Impl` and its own subclass from.
    let package = compile_private_names_package(
        "@test/hidden",
        &spell_private_names(
            r#"
            class Hidden {
              #secret: number = 3;
              #m(): number {
                return 30;
              }
              get #twice(): number {
                return this.#secret * 2;
              }
              hidden(): number {
                return this.#m() + this.#twice;
              }
            }
            /** An exported subclass of an unexported base. */
            export class Impl extends Hidden {
              #secret: number = 4;
              /** Both classes' secrets. */
              both(): number {
                return this.hidden() * 100 + this.#secret;
              }
            }
            "#,
            &["secret", "m", "twice"],
        ),
    );
    let source = spell_private_names(
        r#"
        import { Impl } from "@test/hidden";
        class Sub extends Impl {
          #secret: number = 5;
          mine(): number {
            return this.#secret;
          }
        }
        function main(): string {
          const s = new Sub();
          return [String(s.both()), String(s.mine()), Object.keys(s).join(","), JSON.stringify(s)].join("|");
        }
        "#,
        &["secret"],
    );
    // The engine front end resolves no class in `runtime_types` (SUB-2597),
    // so the script is checked against a copy that exports `Hidden` too.
    let mut checked = package.declaration.clone();
    let hidden = checked
        .runtime_types
        .values()
        .find(|symbol| symbol.name == "Hidden")
        .cloned()
        .unwrap();
    checked.types.insert("Hidden".into(), hidden);
    assert!(
        !package.declaration.types.contains_key("Hidden"),
        "codegen lays `Hidden` out from the runtime types"
    );
    // Node: `3604|5||{}`.
    assert_eq!(
        run_with_private_names_package(package, checked, source, (1, 1)),
        "3604|5||{}"
    );
}

/// `source` with its one access `.y` renamed to the private name `#x` of the
/// class `owner` and the class `A`'s `pn_x` restored to `#x`, which must
/// fail to compile with `expected`.
fn misnamed_private_access(source: &str, owner: &str, expected: &str) {
    let owner = submilli_engine::mangle::package_symbol("main", owner);
    let failure = codegen_only(source, Vec::new(), move |ast| {
        give_private_names(ast);
        let mut renamed = 0;
        for id in ast.expr_ids().unwrap() {
            if let TypedExprKind::FieldAccess {
                name, private_name, ..
            } = &mut ast.try_expr_mut(id).unwrap().kind
                && name.name == "y"
            {
                name.name = "#x".into();
                *private_name = Some(owner.clone());
                renamed += 1;
            }
        }
        assert_eq!(renamed, 1);
    })
    .expect_err("a front end's bad access is refused");
    assert!(failure.contains(expected), "{failure}");
}

#[test]
fn a_private_access_the_tree_cannot_resolve_is_an_internal_failure() {
    // A front end resolves a private name to the class that declares it,
    // on an instance of that class: anything else is its bug, reported at
    // compile time. `{receiver}.y` is the access each case misnames.
    let source = |receiver: &str| {
        format!(
            "class A {{ private pn_x: number = 1; read(): number {{ return this.pn_x; }} }}
             class Other {{ y: number = 2; }}
             function main(): string {{
                 const o = {{ y: 3 }};
                 return String(new A().read() + {receiver}.y);
             }}"
        )
    };
    misnamed_private_access(
        &source("new Other()"),
        "Other",
        "no class `main#Other` of this module declares the private name `#x`",
    );
    misnamed_private_access(
        &source("new Other()"),
        "A",
        "which is no instance of `main#A`",
    );
    misnamed_private_access(&source("o"), "A", "which is no class instance");
}

#[test]
fn a_member_named_like_a_private_names_key_is_refused() {
    let source = r##"
        class A {
            private pn_x: number = 1;
            "#x@main#A": number = 2;
            read(): number { return this.pn_x; }
        }
        function main(): string { return String(new A().read()); }
    "##;
    let failure = codegen_only(source, Vec::new(), |ast| {
        assert_eq!(give_private_names(ast), (1, 1));
    })
    .expect_err("the string-named member would share the private slot");
    assert!(
        failure.contains("has the name a private name's slot or an internal slot is stored under"),
        "{failure}"
    );
}

#[test]
fn this_type_predicates_survive_codegen_and_package_declaration() {
    use submilli_engine::{PredicateKind, PredicateSubject, TypeKind, TypePredicate};

    // Compile a package exporting `Node` and `Leaf extends Node`, then stamp
    // `PredicateSubject::This` predicates onto `Node`'s exported methods as an
    // external front end (ts-rust) does.
    let pkg_source = r#"
        /** Base tree node. */
        export class Node {
            kind: string;
            constructor(kind: string) {
                this.kind = kind;
            }
            /** Returns whether this node is a leaf. */
            isLeaf(): boolean {
                return this.kind === "leaf";
            }
            /** Returns whether this node is a leaf matching `expected`. */
            isLeafKind(expected: string): boolean {
                return this.kind === expected;
            }
            /** Throws unless this node is a leaf. */
            assertLeaf(): void {
                if (this.kind !== "leaf") {
                    throw new Error("not a leaf");
                }
            }
            /** Throws unless this node is a leaf matching `expected`. */
            assertLeafKind(expected: string): void {
                if (this.kind !== expected) {
                    throw new Error("wrong kind");
                }
            }
            /** Throws unless this node has a non-empty kind. */
            assertTruthy(): void {
                if (this.kind.length === 0) {
                    throw new Error("empty");
                }
            }
        }

        /** Leaf node with a numeric value. */
        export class Leaf extends Node {
            value: number;
            constructor(value: number) {
                super("leaf");
                this.value = value;
            }
        }
    "#;
    let modules = [submilli_engine::compile::PackageSourceModule {
        path: submilli_engine::ModulePath::from("lib"),
        source: pkg_source,
    }];
    let stdlib = submilli_engine::Stdlib::core().package_declarations();
    let stdlib_refs: Vec<_> = stdlib.iter().collect();
    let sources = submilli_engine::compile::package_sources(&modules).unwrap();
    let package_modules = submilli_engine::compile::package_modules(&sources);
    let runtime = submilli_engine::runtime_declarations();
    let config = std::collections::BTreeMap::new();
    let mut package = submilli_engine::compile::compile_package_request(
        &submilli_engine::EngineFrontEnd,
        &submilli_engine::PackageRequest {
            name: "@test/tree",
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib_refs,
            dependencies: &[],
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .expect("compile tree package");

    let leaf_ty = Type::ClassRef {
        mangled: submilli_engine::mangle::package_symbol("@test/tree", "Leaf"),
        package: submilli_engine::Package("@test/tree".into()),
        name: "Leaf".into(),
        args: Vec::new(),
    };
    let is_leaf_pred = TypePredicate {
        parameter_index: 0,
        asserted_type: leaf_ty.clone(),
        kind: PredicateKind::Guard,
        subject: PredicateSubject::This,
    };
    let assert_leaf_pred = TypePredicate {
        parameter_index: 0,
        asserted_type: leaf_ty.clone(),
        kind: PredicateKind::Asserts,
        subject: PredicateSubject::This,
    };
    let assert_truthy_pred = TypePredicate {
        parameter_index: 0,
        asserted_type: Type::Unknown,
        kind: PredicateKind::AssertsTruthy,
        subject: PredicateSubject::This,
    };
    let TypeKind::Class { methods, .. } =
        &mut package.declaration.types.get_mut("Node").unwrap().kind
    else {
        panic!("expected Node class");
    };
    methods.get_mut("isLeaf").unwrap().predicate = Some(is_leaf_pred.clone());
    methods.get_mut("isLeafKind").unwrap().predicate = Some(is_leaf_pred.clone());
    methods.get_mut("assertLeaf").unwrap().predicate = Some(assert_leaf_pred.clone());
    methods.get_mut("assertLeafKind").unwrap().predicate = Some(assert_leaf_pred.clone());
    methods.get_mut("assertTruthy").unwrap().predicate = Some(assert_truthy_pred.clone());
    package.declaration.check_type_limits().unwrap();

    // PackageDeclaration JSON roundtrip preserves `PredicateSubject::This`.
    let json = serde_json::to_string(&package.declaration).unwrap();
    assert!(json.contains(r#""subject":"This""#), "{json}");
    let decoded: submilli_engine::PackageDeclaration = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, package.declaration);

    // Both `.d.ts` and docs renderers emit `this is Leaf` / `asserts this is Leaf` / `asserts this`.
    let d_ts = submilli_engine::packages::render_packages_d_ts(&[&decoded], &[]);
    assert!(d_ts.contains("isLeaf(): this is Leaf;"), "{d_ts}");
    assert!(
        d_ts.contains("isLeafKind(expected: string): this is Leaf;"),
        "{d_ts}"
    );
    assert!(
        d_ts.contains("assertLeaf(): asserts this is Leaf;"),
        "{d_ts}"
    );
    assert!(d_ts.contains("assertTruthy(): asserts this;"), "{d_ts}");
    let docs = submilli_engine::packages::render_declarations(&decoded);
    assert!(docs.contains("isLeaf(): this is Leaf;"), "{docs}");
    assert!(
        docs.contains("isLeafKind(expected: string): this is Leaf;"),
        "{docs}"
    );
    assert!(
        docs.contains("assertLeaf(): asserts this is Leaf;"),
        "{docs}"
    );
    assert!(docs.contains("assertTruthy(): asserts this;"), "{docs}");

    // Compile and run a consumer script whose faked `TypedAst` carries
    // `PredicateSubject::This` on `MethodCall.type_predicate`. Calling
    // `isLeafKind(tag)` also checks that a `this` predicate on a method with
    // parameters does not mis-narrow parameter 0 (`tag`) as `Leaf`.
    let consumer = r#"
        import { Node, Leaf } from "@test/tree";
        function readValue(n: Node, tag: string): number {
            if (n.isLeafKind(tag) && tag.length > 0 && n.isLeaf() && n instanceof Leaf) {
                return n.value;
            }
            return -1;
        }
        function main(): string {
            const leaf: Node = new Leaf(42);
            const branch: Node = new Node("branch");
            const tag: string = "leaf";
            leaf.assertTruthy();
            leaf.assertLeaf();
            leaf.assertLeafKind(tag);
            let threw = false;
            try {
                branch.assertLeaf();
            } catch (_e) {
                threw = true;
            }
            return [
                String(readValue(leaf, tag)),
                String(readValue(branch, tag)),
                String(threw),
            ].join("|");
        }
    "#;
    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib_refs: Vec<_> = stdlib.iter().collect();
            let deps = [&decoded];
            let mut request = submilli_engine::script_request(&stdlib_refs);
            request.dependencies = &deps;
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                consumer.to_string(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;
            let mut stamped = 0usize;
            for id in ast.expr_ids().unwrap() {
                if let TypedExprKind::MethodCall {
                    member: submilli_engine::Member::Named(name),
                    type_predicate,
                    ..
                } = &mut ast.try_expr_mut(id).unwrap().kind
                {
                    match name.name.as_str() {
                        "isLeaf" | "isLeafKind" => {
                            *type_predicate = Some(Box::new(is_leaf_pred.clone()));
                            stamped += 1;
                        }
                        "assertLeaf" | "assertLeafKind" => {
                            *type_predicate = Some(Box::new(assert_leaf_pred.clone()));
                            stamped += 1;
                        }
                        "assertTruthy" => {
                            *type_predicate = Some(Box::new(assert_truthy_pred.clone()));
                            stamped += 1;
                        }
                        _ => {}
                    }
                }
            }
            assert_eq!(stamped, 6);
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(std::iter::once(&decoded))
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                consumer,
                "this-predicate.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();
            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let package_module = wasmtime::Module::new(&engine, &package.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &package_module,
                        declaration: &decoded,
                        type_info: &package.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();
    // Node: `42|-1|true`.
    assert_eq!(output, "42|-1|true");
}

/// Maps placeholder static-method mangled names (`<Class>#static#sa_get_<p>` /
/// `sa_set_<p>`) onto the static-accessor function names ts-rust emits
/// (`<Class>#static#<p>#<get>` / `#<set>`).
fn remap_static_accessor_mangled(
    mangled: &submilli_engine::MangledName,
) -> Option<submilli_engine::MangledName> {
    let raw = mangled.as_str();
    let (prefix, member) = raw.rsplit_once("#static#")?;
    let class_mangled = if let Some(rest) = prefix.strip_prefix("mod:") {
        let (pkg, rest) = rest.split_once('#')?;
        let (module, class) = rest.split_once('#')?;
        submilli_engine::mangle::package_module_symbol(pkg, module, class)
    } else {
        let (pkg, class) = prefix.split_once('#')?;
        submilli_engine::mangle::package_symbol(pkg, class)
    };
    if let Some(prop) = member.strip_prefix("sa_get_") {
        return Some(submilli_engine::mangle::extend(
            &submilli_engine::mangle::static_member(&class_mangled, prop),
            "<get>",
        ));
    }
    if let Some(prop) = member.strip_prefix("sa_set_") {
        return Some(submilli_engine::mangle::extend(
            &submilli_engine::mangle::static_member(&class_mangled, prop),
            "<set>",
        ));
    }
    None
}

/// A fake front end standing in for ts-rust when compiling a package whose
/// exported classes declare `static get`/`static set` accessors.
struct StaticAccessorsFrontEnd;

impl submilli_engine::FrontEnd for StaticAccessorsFrontEnd {
    fn parse_script(&self, source: String, file: FileId) -> Box<dyn submilli_engine::ParsedScript> {
        submilli_engine::EngineFrontEnd.parse_script(source, file)
    }

    fn check_package(
        &self,
        request: &submilli_engine::PackageRequest<'_>,
    ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
        let mut checked = submilli_engine::EngineFrontEnd.check_package(request)?;
        for function in &mut checked.typed_ast.functions {
            if let Some(renamed) = remap_static_accessor_mangled(&function.mangled_name) {
                function.mangled_name = renamed;
            }
        }
        for export in &mut checked.typed_ast.exports {
            if let Some(renamed) = remap_static_accessor_mangled(&export.target) {
                export.target = renamed.clone();
                export.public_name = renamed;
            }
        }
        for id in checked.typed_ast.expr_ids().unwrap() {
            if let TypedExprKind::Call { mangled, .. } =
                &mut checked.typed_ast.try_expr_mut(id).unwrap().kind
                && let Some(renamed) = remap_static_accessor_mangled(mangled)
            {
                *mangled = renamed;
            }
        }
        let transform_class = |symbol: &mut submilli_engine::TypeSymbol| {
            let submilli_engine::TypeKind::Class {
                statics,
                static_visibility,
                static_accessors,
                ..
            } = &mut symbol.kind
            else {
                return;
            };
            let keys: Vec<String> = statics
                .keys()
                .filter(|name| name.starts_with("sa_get_") || name.starts_with("sa_set_"))
                .cloned()
                .collect();
            for key in keys {
                let sig = statics.remove(&key).unwrap();
                let mut visibility = static_visibility
                    .remove(&key)
                    .unwrap_or(submilli_engine::Visibility::Public);
                let function = remap_static_accessor_mangled(
                    &submilli_engine::mangle::static_member(&symbol.mangled_name, &key),
                )
                .unwrap();
                let (accessor, is_brand) = if let Some(prop) = key.strip_prefix("sa_get_") {
                    let is_brand = prop == "brand";
                    let prop_name = if is_brand {
                        "#brand".to_string()
                    } else {
                        prop.to_string()
                    };
                    if prop == "prot" {
                        visibility = submilli_engine::Visibility::Protected;
                    }
                    // For `widened`, advertise a narrower authored type (`number`) while
                    // the producer function returns `number | string` in `runtime_functions`.
                    let ret_ty = if prop == "widened" {
                        submilli_engine::Type::Number
                    } else {
                        sig.ret
                    };
                    (
                        submilli_engine::AccessorSig::Getter {
                            name: prop_name,
                            ret_ty,
                            private_name: is_brand,
                            abstract_member: false,
                        },
                        is_brand,
                    )
                } else {
                    let prop = key.strip_prefix("sa_set_").unwrap();
                    let mut param = sig.params.into_iter().next().unwrap();
                    // For `widened_in`, advertise a narrower authored parameter type
                    // (`number`) while the producer function takes `number | string`
                    // in `runtime_functions`.
                    if prop == "widened_in" {
                        param.ty = submilli_engine::Type::Number;
                    }
                    (
                        submilli_engine::AccessorSig::Setter {
                            name: prop.to_string(),
                            param,
                            private_name: false,
                            abstract_member: false,
                        },
                        false,
                    )
                };
                if is_brand {
                    visibility = submilli_engine::Visibility::Private;
                }
                static_accessors.push(submilli_engine::StaticAccessorSig {
                    accessor,
                    function,
                    visibility,
                    inherited_from: None,
                    reads_this: false,
                    doc: sig.doc,
                });
            }
        };
        for symbol in checked.declaration.types.values_mut() {
            transform_class(symbol);
        }
        for module in checked.typed_ast.internal_modules.values_mut() {
            for symbol in module.types.values_mut() {
                transform_class(symbol);
            }
        }
        checked.declaration.refresh_shapes();
        Ok(checked)
    }
}

/// SUB-2643: a package class's `static_accessors` cross the package boundary:
/// codegen imports their functions, collects their shapes/classes/closures,
/// marks classes used only through static accessors reachable, applies
/// `runtime_functions` widening, and skips private / `#private` halves.
#[test]
fn static_accessors_cross_a_package_boundary() {
    let package_source = r#"
        export class Payload {
            value: number;
            constructor(value: number) {
                this.value = value;
            }
        }

        export class Box {
            private static _count: number = 3;
            private static _tag: string = "init";

            static sa_get_size(): number {
                return Box._count;
            }
            static sa_set_size(v: number): void {
                Box._count = v;
            }
            static sa_get_label(): string {
                return Box._tag + ":" + String(Box._count);
            }
            static sa_set_label(v: number): void {
                Box._tag = "n" + String(v);
            }
            static sa_get_meta(): { count: number; tag: string } {
                return { count: Box._count, tag: Box._tag };
            }
            static sa_set_meta(m: { count: number; tag: string }): void {
                Box._count = m.count;
                Box._tag = m.tag;
            }
            static sa_get_handler(): (x: number) => number {
                return (x: number) => x + Box._count;
            }
            static sa_get_instance(): Payload {
                return new Payload(Box._count * 10);
            }
            static sa_get_prot(): number {
                return Box._count + 100;
            }
            private static sa_get_hidden(): number {
                return 999;
            }
            private static sa_get_brand(): number {
                return 888;
            }
            static sa_get_widened(): number | string {
                return Box._count;
            }
            static sa_set_widened_in(v: number | string): void {
                if (typeof v === "number") {
                    Box._count = v;
                }
            }
            static sa_get_noop(): void {}
        }

        export class Solo {
            static sa_get_magic(): number {
                return 42;
            }
        }
    "#;

    let compile_pkg = |front_end: &dyn submilli_engine::FrontEnd| {
        let modules = [submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: package_source,
        }];
        let stdlib = submilli_engine::Stdlib::core().package_declarations();
        let stdlib: Vec<_> = stdlib.iter().collect();
        let sources = submilli_engine::compile::package_sources(&modules).unwrap();
        let package_modules = submilli_engine::compile::package_modules(&sources);
        let runtime = submilli_engine::runtime_declarations();
        let config = std::collections::BTreeMap::new();
        submilli_engine::compile::compile_package_request(
            front_end,
            &submilli_engine::PackageRequest {
                name: "@test/static-acc",
                root_module: &submilli_engine::ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: submilli_engine::PackageSurface::Public,
            },
        )
        .expect("compile static-accessors package")
    };

    // Compile the real package with `static_accessors`, plus a placeholder declaration
    // so the engine typechecker can check the consumer's placeholder calls before rewrite.
    let package = compile_pkg(&StaticAccessorsFrontEnd);
    let placeholder_declaration = compile_pkg(&submilli_engine::EngineFrontEnd).declaration;

    // Sanity-check that the compiled package really has NO `sa_*` left in `statics`
    // and carries them exclusively in `static_accessors`.
    let submilli_engine::TypeKind::Class {
        statics,
        static_accessors,
        ..
    } = &package.declaration.types["Box"].kind
    else {
        panic!("Box is a class");
    };
    assert!(statics.is_empty(), "expected empty statics: {statics:?}");
    assert_eq!(static_accessors.len(), 14);

    let consumer_source = r#"
        import { Box, Solo } from "@test/static-acc";

        function main(): string {
            const initial = Box.sa_get_size();
            Box.sa_set_size(7);
            const updated = Box.sa_get_size();
            Box.sa_set_label(9);
            const label = Box.sa_get_label();
            const meta = Box.sa_get_meta();
            Box.sa_set_meta({ count: 8, tag: "set" });
            const metaAfter = Box.sa_get_meta();
            Box.sa_set_widened_in(7);
            Box.sa_set_label(9);
            Box.sa_get_noop();
            const handler = Box.sa_get_handler();
            const payload = Box.sa_get_instance();
            const prot = Box.sa_get_prot();
            const widened = Box.sa_get_widened();
            const magic = Solo.sa_get_magic();
            return [
                String(initial),
                String(updated),
                label,
                meta.tag + "=" + String(meta.count),
                metaAfter.tag + "=" + String(metaAfter.count),
                String(handler(5)),
                String(payload.value),
                String(prot),
                String(widened),
                String(magic),
            ].join("|");
        }
    "#;

    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib: Vec<_> = stdlib.iter().collect();
            let dependencies = [&placeholder_declaration];
            let mut request = submilli_engine::script_request(&stdlib);
            request.dependencies = &dependencies;
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                consumer_source.to_string(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

            // Rewrite consumer calls to the static-accessor function names.
            let mut ast = checked.typed_ast;
            let mut rewritten = 0usize;
            for id in ast.expr_ids().unwrap() {
                if let TypedExprKind::Call { mangled, .. } = &mut ast.try_expr_mut(id).unwrap().kind
                    && let Some(renamed) = remap_static_accessor_mangled(mangled)
                {
                    *mangled = renamed;
                    rewritten += 1;
                }
            }
            assert_eq!(rewritten, 16);

            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(std::iter::once(&package.declaration))
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                consumer_source,
                "static-accessors.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();

            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let package_module = wasmtime::Module::new(&engine, &package.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &package_module,
                        declaration: &package.declaration,
                        type_info: &package.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();

    assert_eq!(output, "3|7|n9:7|n9=7|set=8|12|70|107|7|42");
}

/// SUB-2643: `PackageSurface::WithTests` exports internal classes' static
/// accessors, `compile_capabilities` derives capabilities from calls to
/// dependency static accessors, `exported_signature_types` checks public (not
/// private) static accessors, and `init_guard` checks TDZ on local static
/// accessor calls before class initialization.
#[test]
fn static_accessors_test_exports_capabilities_and_tdz() {
    struct CapRewriteFrontEnd<'a>(&'a submilli_engine::PackageDeclaration);
    impl submilli_engine::FrontEnd for CapRewriteFrontEnd<'_> {
        fn parse_script(
            &self,
            source: String,
            file: FileId,
        ) -> Box<dyn submilli_engine::ParsedScript> {
            submilli_engine::EngineFrontEnd.parse_script(source, file)
        }
        fn check_package(
            &self,
            request: &submilli_engine::PackageRequest<'_>,
        ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
            let deps = [self.0];
            let req = submilli_engine::PackageRequest {
                dependencies: &deps,
                ..*request
            };
            let mut checked = submilli_engine::EngineFrontEnd.check_package(&req)?;
            for id in checked.typed_ast.expr_ids().unwrap() {
                if let TypedExprKind::Call { mangled, .. } =
                    &mut checked.typed_ast.try_expr_mut(id).unwrap().kind
                    && let Some(renamed) = remap_static_accessor_mangled(mangled)
                {
                    *mangled = renamed;
                }
            }
            Ok(checked)
        }
    }

    // 1. PackageSurface::WithTests exports an internal module class's static accessor.
    let modules = [
        submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("internal"),
            source: r#"
                export class Helper {
                    static sa_get_num(): number { return 11; }
                }
            "#,
        },
        submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: r#"
                import { Helper } from "./internal";
                export function read(): number { return Helper.sa_get_num(); }
            "#,
        },
    ];
    let stdlib = submilli_engine::Stdlib::core().package_declarations();
    let stdlib: Vec<_> = stdlib.iter().collect();
    let sources = submilli_engine::compile::package_sources(&modules).unwrap();
    let package_modules = submilli_engine::compile::package_modules(&sources);
    let runtime = submilli_engine::runtime_declarations();
    let config = std::collections::BTreeMap::new();
    let with_tests = submilli_engine::compile::compile_package_request(
        &StaticAccessorsFrontEnd,
        &submilli_engine::PackageRequest {
            name: "@test/internal-sa",
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib,
            dependencies: &[],
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::WithTestModules,
        },
    )
    .expect("compile package with tests");
    // Ensure the internal module's static accessor function is exported in Wasm.
    let engine = RuntimeConfig::default().engine().unwrap();
    let module = wasmtime::Module::new(&engine, &with_tests.wasm).unwrap();
    assert!(
        module
            .exports()
            .any(|export| export.name().ends_with("Helper#static#num#<get>")),
        "missing internal static accessor test export: {:?}",
        module.exports().map(|e| e.name()).collect::<Vec<_>>()
    );

    // 2. `compile_capabilities` derives capability requirements from static getter + setter calls.
    let mut cap_dep = submilli_engine::PackageDeclaration::with_package("@test/cap-sa");
    let store_mangled = submilli_engine::mangle::package_symbol("@test/cap-sa", "Store");
    let get_fn = submilli_engine::mangle::extend(
        &submilli_engine::mangle::static_member(&store_mangled, "current"),
        "<get>",
    );
    let set_fn = submilli_engine::mangle::extend(
        &submilli_engine::mangle::static_member(&store_mangled, "target"),
        "<set>",
    );
    cap_dep.types.insert(
        "Store".into(),
        submilli_engine::TypeSymbol {
            name: "Store".into(),
            mangled_name: store_mangled.clone(),
            declaration_span: submilli_engine::Span::at(FileId(0)),
            kind: submilli_engine::TypeKind::Class {
                abstract_class: false,
                generics: Default::default(),
                fields: std::collections::BTreeMap::new(),
                narrowing_checks: std::collections::BTreeMap::new(),
                methods: std::collections::BTreeMap::new(),
                method_visibility: std::collections::BTreeMap::new(),
                accessors: Vec::new(),
                constructor: Vec::new(),
                constructor_visibility: submilli_engine::Visibility::Public,
                statics: std::collections::BTreeMap::new(),
                static_visibility: std::collections::BTreeMap::new(),
                static_fields: std::collections::BTreeMap::new(),
                static_accessors: vec![
                    submilli_engine::StaticAccessorSig {
                        accessor: submilli_engine::AccessorSig::Getter {
                            name: "current".into(),
                            ret_ty: submilli_engine::Type::String,
                            private_name: false,
                            abstract_member: false,
                        },
                        function: get_fn.clone(),
                        visibility: submilli_engine::Visibility::Public,
                        inherited_from: None,
                        reads_this: false,
                        doc: submilli_engine::doc_comment::doc(
                            FileId(0),
                            "/** @capability store.read */",
                        ),
                    },
                    submilli_engine::StaticAccessorSig {
                        accessor: submilli_engine::AccessorSig::Setter {
                            name: "target".into(),
                            param: submilli_engine::Param::new(
                                "target",
                                submilli_engine::Type::String,
                            ),
                            private_name: false,
                            abstract_member: false,
                        },
                        function: set_fn.clone(),
                        visibility: submilli_engine::Visibility::Public,
                        inherited_from: None,
                        reads_this: false,
                        doc: submilli_engine::doc_comment::doc(
                            FileId(0),
                            "/** @capability store.write { target } */",
                        ),
                    },
                ],
                extends: None,
                implements: Vec::new(),
                doc: None,
            },
            type_only: false,
        },
    );
    // Build a consumer TypedAst with calls to `get_fn` and `set_fn`.
    let mut cap_placeholder = cap_dep.clone();
    if let submilli_engine::TypeKind::Class {
        statics,
        static_visibility,
        ..
    } = &mut cap_placeholder.types.get_mut("Store").unwrap().kind
    {
        statics.insert(
            "sa_get_current".into(),
            submilli_engine::MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: Vec::new(),
                ret: submilli_engine::Type::String,
                predicate: None,
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
        );
        static_visibility.insert("sa_get_current".into(), submilli_engine::Visibility::Public);
        statics.insert(
            "sa_set_target".into(),
            submilli_engine::MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: vec![submilli_engine::Param::new(
                    "target",
                    submilli_engine::Type::String,
                )],
                ret: submilli_engine::Type::Void,
                predicate: None,
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
        );
        static_visibility.insert("sa_set_target".into(), submilli_engine::Visibility::Public);
    }
    let cap_script = r#"
        import { Store } from "@test/cap-sa";
        export function run(): string {
            Store.sa_set_target("prod");
            return Store.sa_get_current();
        }
    "#;
    let cap_modules = [submilli_engine::compile::PackageSourceModule {
        path: submilli_engine::ModulePath::from("lib"),
        source: cap_script,
    }];
    let cap_sources = submilli_engine::compile::package_sources(&cap_modules).unwrap();
    let cap_pkg_modules = submilli_engine::compile::package_modules(&cap_sources);
    let cap_deps = [&cap_dep];
    let compiled_cap = submilli_engine::compile::compile_package_request(
        &CapRewriteFrontEnd(&cap_placeholder),
        &submilli_engine::PackageRequest {
            name: "@test/cap-consumer",
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &cap_pkg_modules,
            sources: &cap_sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib,
            dependencies: &cap_deps,
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .expect("compile capability consumer");
    let req_caps: Vec<_> = compiled_cap
        .required_capabilities
        .iter()
        .map(|c| (c.capability.as_str(), c.filter.as_deref()))
        .collect();
    assert!(
        req_caps.contains(&("store.read", None)),
        "missing store.read in {req_caps:?}"
    );
    assert!(
        req_caps.contains(&("store.write", Some("target == \"prod\""))),
        "missing store.write filter in {req_caps:?}"
    );

    // 3. `exported_signature_types` diagnoses public static getters and setters
    //    leaking private types, while allowing private and `#private` static accessors.
    let leak_modules = [submilli_engine::compile::PackageSourceModule {
        path: submilli_engine::ModulePath::from("lib"),
        source: r#"
            interface PubGetLeak { a: number; }
            interface PubSetLeak { b: number; }
            interface PrivOnly { c: number; }
            interface BrandOnly { d: number; }
            export class Leaky {
                static sa_get_pub(): PubGetLeak { return { a: 1 }; }
                static sa_set_pub(_v: PubSetLeak): void {}
                private static sa_get_priv(): PrivOnly { return { c: 2 }; }
                private static sa_get_brand(): BrandOnly { return { d: 3 }; }
            }
        "#,
    }];
    let leak_sources = submilli_engine::compile::package_sources(&leak_modules).unwrap();
    let leak_pkg_modules = submilli_engine::compile::package_modules(&leak_sources);
    let leak_err = submilli_engine::compile::compile_package_request(
        &StaticAccessorsFrontEnd,
        &submilli_engine::PackageRequest {
            name: "@test/leak-sa",
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &leak_pkg_modules,
            sources: &leak_sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib,
            dependencies: &[],
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .expect_err("public static accessors leaking private types must be rejected");
    assert!(
        leak_err
            .diagnostics
            .iter()
            .any(|d| d.message.contains("uses private type `PubGetLeak`")),
        "{:?}",
        leak_err.diagnostics
    );
    assert!(
        leak_err
            .diagnostics
            .iter()
            .any(|d| d.message.contains("uses private type `PubSetLeak`")),
        "{:?}",
        leak_err.diagnostics
    );
    assert!(
        !leak_err
            .diagnostics
            .iter()
            .any(|d| d.message.contains("PrivOnly") || d.message.contains("BrandOnly")),
        "private/#private static accessor types should not be diagnosed: {:?}",
        leak_err.diagnostics
    );

    // 4. Local static accessor respects class TDZ before `class Late` initializes.
    let tdz_source = r#"
        function readEarly(): number {
            return Late.sa_get_val();
        }
        let outcome = "no-throw";
        try {
            readEarly();
        } catch (e) {
            if (e instanceof Error) {
                outcome = e.name + ":" + e.message;
            }
        }
        class Late {
            static sa_get_val(): number { return 5; }
        }
        function main(): string {
            return outcome + "|" + String(Late.sa_get_val());
        }
    "#;
    let tdz_output = run(tdz_source, |ast| {
        for function in &mut ast.functions {
            if let Some(renamed) = remap_static_accessor_mangled(&function.mangled_name) {
                function.mangled_name = renamed;
            }
        }
        for decl in &mut ast.types {
            if let submilli_engine::TypedTypeDecl::Class(class) = decl {
                class.static_methods.remove("sa_get_val");
            }
        }
        for id in ast.expr_ids().unwrap() {
            if let TypedExprKind::Call { mangled, .. } = &mut ast.try_expr_mut(id).unwrap().kind
                && let Some(renamed) = remap_static_accessor_mangled(mangled)
            {
                *mangled = renamed;
            }
        }
    });
    assert_eq!(
        tdz_output,
        "ReferenceError:Cannot access 'Late' before initialization|5"
    );
}

#[test]
fn type_only_exports_survive_codegen_and_package_declaration() {
    // Exercise the full `compile_checked_package` pipeline (rules, authority,
    // codegen) with `type_only = true` coming from a front end (as ts-rust does
    // for `export type { Handle, Mode, Tag, scale, limit }`).
    struct TypeOnlyFrontEnd;
    impl submilli_engine::FrontEnd for TypeOnlyFrontEnd {
        fn parse_script(
            &self,
            source: String,
            file: FileId,
        ) -> Box<dyn submilli_engine::ParsedScript> {
            submilli_engine::EngineFrontEnd.parse_script(source, file)
        }

        fn check_package(
            &self,
            request: &submilli_engine::PackageRequest<'_>,
        ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
            let mut checked = submilli_engine::EngineFrontEnd.check_package(request)?;
            for name in ["Handle", "Mode", "Tag"] {
                checked
                    .declaration
                    .types
                    .get_mut(name)
                    .unwrap_or_else(|| panic!("missing exported type `{name}`"))
                    .type_only = true;
            }
            for name in ["scale", "limit"] {
                checked
                    .declaration
                    .values
                    .get_mut(name)
                    .unwrap_or_else(|| panic!("missing exported value `{name}`"))
                    .type_only = true;
            }
            Ok(checked)
        }
    }

    let pkg_source = r#"
        /** Handle returned by `makeHandle`. */
        export class Handle {
            static label: string = "handle";
            value: number;
            constructor(value: number) {
                this.value = value;
            }
            doubled(): number {
                return this.value * 2;
            }
        }

        export enum Mode {
            Idle = 0,
            Active = 1,
        }

        export enum Tag {
            Ok = "ok",
            Err = "err",
        }

        export function makeHandle(value: number): Handle {
            return new Handle(value);
        }

        export function currentMode(): Mode {
            return Mode.Active;
        }

        export function currentTag(): Tag {
            return Tag.Ok;
        }

        export function describe(handle: Handle, mode: Mode, tag: Tag): string {
            return String(handle.value) + ":" + String(mode) + ":" + tag;
        }

        export function scale(value: number): number {
            return value * 2;
        }

        export const limit: number = 3;
    "#;
    let modules = [submilli_engine::compile::PackageSourceModule {
        path: submilli_engine::ModulePath::from("lib"),
        source: pkg_source,
    }];
    let stdlib = submilli_engine::Stdlib::core().package_declarations();
    let stdlib_refs: Vec<_> = stdlib.iter().collect();
    let sources = submilli_engine::compile::package_sources(&modules).unwrap();
    let package_modules = submilli_engine::compile::package_modules(&sources);
    let runtime = submilli_engine::runtime_declarations();
    let config = std::collections::BTreeMap::new();

    let package = submilli_engine::compile::compile_package_request(
        &TypeOnlyFrontEnd,
        &submilli_engine::PackageRequest {
            name: "@test/typeonly",
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib_refs,
            dependencies: &[],
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .expect("compile typeonly package");

    let json = serde_json::to_string(&package.declaration).unwrap();
    let decoded: submilli_engine::PackageDeclaration = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, package.declaration);
    for name in ["Handle", "Mode", "Tag"] {
        assert!(
            decoded.types[name].type_only,
            "type_only should round-trip for `{name}`"
        );
    }
    for name in ["scale", "limit"] {
        assert!(
            decoded.values[name].type_only,
            "type_only should round-trip for `{name}`"
        );
    }

    let d_ts = submilli_engine::packages::render_packages_d_ts(&[&decoded], &[]);
    assert!(d_ts.contains("  class Handle {\n"), "{d_ts}");
    assert!(!d_ts.contains("export class Handle"), "{d_ts}");
    assert!(d_ts.contains("  }\n  export type { Handle };\n"), "{d_ts}");
    assert!(d_ts.contains("  enum Mode {\n"), "{d_ts}");
    assert!(!d_ts.contains("export enum Mode"), "{d_ts}");
    assert!(d_ts.contains("  }\n  export type { Mode };\n"), "{d_ts}");
    assert!(d_ts.contains("  enum Tag {\n"), "{d_ts}");
    assert!(!d_ts.contains("export enum Tag"), "{d_ts}");
    assert!(d_ts.contains("  }\n  export type { Tag };\n"), "{d_ts}");

    let docs = submilli_engine::packages::render_declarations(&decoded);
    assert!(docs.contains("export type { Handle };"), "{docs}");
    assert!(docs.contains("export type { Mode };"), "{docs}");
    assert!(docs.contains("export type { Tag };"), "{docs}");

    // Consumer uses the type-only exports only in type positions (via
    // `import type`), never as runtime values (`new Handle()`, `Handle.label`,
    // `Mode.Active`, `Tag.Ok`, `scale(1)`).
    let consumer = r#"
        import type { Handle, Mode, Tag, scale, limit } from "@test/typeonly";
        import {
            makeHandle,
            currentMode,
            currentTag,
            describe,
        } from "@test/typeonly";

        function inspect(handle: Handle, mode: Mode, tag: Tag): string {
            return String(handle.value) + "|" + String(handle.doubled()) + "|" + describe(handle, mode, tag);
        }

        function main(): string {
            const handle: Handle = makeHandle(21);
            const mode: Mode = currentMode();
            const tag: Tag = currentTag();
            const triple: typeof scale = (value) => value * 3;
            const most: typeof limit = 4;
            return inspect(handle, mode, tag) + "|" + String(triple(most));
        }
    "#;
    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib_refs: Vec<_> = stdlib.iter().collect();
            let deps = [&decoded];
            let mut request = submilli_engine::script_request(&stdlib_refs);
            request.dependencies = &deps;
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                consumer.to_string(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let ast = submilli_engine::desugar(
                submilli_engine::capture(checked.typed_ast).unwrap(),
                FileId(0),
            )
            .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(std::iter::once(&decoded))
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                consumer,
                "type-only-consumer.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();
            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let package_module = wasmtime::Module::new(&engine, &package.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &package_module,
                        declaration: &decoded,
                        type_info: &package.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();
    // Node: `21|42|21:1:ok|12`.
    assert_eq!(output, "21|42|21:1:ok|12");
}

#[test]
fn overloaded_package_function_value_and_calls() {
    use std::collections::BTreeMap;
    use submilli_engine::{GenericParameters, NamespaceSymbol, TypedChainPart};

    let pkg_source = r##"
        let logCount: number = 0;

        export function parse(text: string, radix?: number): number {
            const r = radix === undefined ? 10 : radix;
            return Number.parseInt(text, r);
        }

        export function format(v: string | number): number | string {
            if (typeof v === "string") {
                return v.length;
            }
            return "#" + String(v);
        }

        export function log(msg: string, echo?: boolean): void | string {
            logCount = logCount + 1;
            if (echo === true) {
                return "echo:" + msg + ":" + String(logCount);
            }
            return undefined;
        }

        export function join(first: string | number, ...items: (string | number)[]): string | number {
            if (typeof first === "string") {
                let out = "";
                for (let i = 0; i < items.length; i = i + 1) {
                    if (i > 0) {
                        out = out + first;
                    }
                    out = out + String(items[i]);
                }
                return out;
            }
            let sum = first;
            for (let i = 0; i < items.length; i = i + 1) {
                sum = sum + (items[i] as number);
            }
            return sum;
        }

        export function nsParse(text: string, radix?: number): number {
            const r = radix === undefined ? 10 : radix;
            return Number.parseInt(text, r) + 1;
        }

        export function getParse(): (text: string, radix?: number) => number {
            return parse;
        }

        export function mixedRest(a: string | number, ...r: number[]): string | number {
            if (typeof a === "string") {
                return a + ":" + String(r.length);
            }
            let total = a;
            for (let i = 0; i < r.length; i = i + 1) {
                total = total + r[i];
            }
            return total;
        }

        export function sum(...nums: number[]): number {
            let total = 0;
            for (let i = 0; i < nums.length; i = i + 1) {
                total = total + nums[i];
            }
            return total;
        }

        export function ignoreExtra(a: number | string): number | string {
            return a;
        }

        export function zeroOrOne(x?: number): number {
            return x === undefined ? 99 : x + 1;
        }

        export function mismatchedRest(
            a: string | number,
            b?: string | number,
            ...rest: (string | number)[]
        ): string | number {
            if (typeof a === "string") {
                let out = a;
                if (b !== undefined) {
                    out = out + "," + String(b);
                }
                for (let i = 0; i < rest.length; i = i + 1) {
                    out = out + "," + String(rest[i]);
                }
                return out;
            }
            return a + (b as number) + (rest[0] as number);
        }

        export function restBackedByLonger(
            a: string | number,
            b?: string | number,
            c?: string,
        ): string | number {
            if (typeof a === "string") {
                return a + "|" + String(b) + "|" + String(c);
            }
            return a + (b as number);
        }

        export function restBackedByNonRestSameArity(
            a: string | number,
            b?: number,
        ): string | number {
            if (typeof a === "string") {
                return a + ":" + String(b);
            }
            return a + 10;
        }

        export function acceptObj(x: string, opts?: { unseenOpt: number }): string {
            if (opts === undefined) {
                return x + ":none";
            }
            return x + ":" + String(opts.unseenOpt);
        }
    "##;
    let mut package = compile_overloads_package("@test/overloads", pkg_source, false);
    let no_gen = GenericParameters::default;

    package.declaration.values.get_mut("parse").unwrap().kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("text", Type::String, false)],
            Type::Number,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("text", Type::String, false),
                overload_param("radix", Type::Number, false),
            ],
            Type::Number,
        )],
    );
    package.declaration.values.get_mut("format").unwrap().kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("v", Type::String, false)],
            Type::Number,
        ),
        vec![(
            no_gen(),
            vec![overload_param("v", Type::Number, false)],
            Type::String,
        )],
    );
    package.declaration.values.get_mut("log").unwrap().kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("msg", Type::String, false)],
            Type::Void,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("msg", Type::String, false),
                overload_param("echo", Type::Boolean, false),
            ],
            Type::String,
        )],
    );
    package.declaration.values.get_mut("join").unwrap().kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("sep", Type::String, false),
                overload_param("parts", Type::Array(Box::new(Type::String)), true),
            ],
            Type::String,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("first", Type::Number, false),
                overload_param("rest", Type::Array(Box::new(Type::Number)), true),
            ],
            Type::Number,
        )],
    );
    let mut ns_parse_sym = package.declaration.values.remove("nsParse").unwrap();
    ns_parse_sym.kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("text", Type::String, false)],
            Type::Number,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("text", Type::String, false),
                overload_param("radix", Type::Number, false),
            ],
            Type::Number,
        )],
    );
    let ns_parse_mangled = ns_parse_sym.mangled_name.clone();
    package.declaration.namespaces.insert(
        "ns".to_string(),
        NamespaceSymbol {
            name: "ns".to_string(),
            mangled_prefix: submilli_engine::mangle::package_symbol("@test/overloads", "ns"),
            values: BTreeMap::from([("parse".to_string(), ns_parse_sym)]),
            types: BTreeMap::new(),
            namespaces: BTreeMap::new(),
            doc: None,
            declaration_span: submilli_engine::Span::at(FileId(0)),
        },
    );
    package
        .declaration
        .values
        .get_mut("mixedRest")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("a", Type::String, false)],
            Type::String,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("a", Type::Number, false),
                overload_param("r", Type::Array(Box::new(Type::Number)), true),
            ],
            Type::Number,
        )],
    );
    package.declaration.values.get_mut("sum").unwrap().kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("a", Type::Number, false),
                overload_param("b", Type::Number, false),
            ],
            Type::Number,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("a", Type::Number, false),
                overload_param("b", Type::Number, false),
                overload_param("c", Type::Number, false),
            ],
            Type::Number,
        )],
    );
    package
        .declaration
        .values
        .get_mut("ignoreExtra")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("a", Type::Number, false),
                overload_param("b", Type::Number, false),
            ],
            Type::Number,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("a", Type::String, false),
                overload_param("b", Type::String, false),
            ],
            Type::String,
        )],
    );
    package
        .declaration
        .values
        .get_mut("zeroOrOne")
        .unwrap()
        .kind = overloaded_fn(
        (no_gen(), vec![], Type::Number),
        vec![(
            no_gen(),
            vec![overload_param("x", Type::Number, false)],
            Type::Number,
        )],
    );
    package
        .declaration
        .values
        .get_mut("mismatchedRest")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("a", Type::String, false),
                overload_param("r", Type::Array(Box::new(Type::String)), true),
            ],
            Type::String,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("a", Type::Number, false),
                overload_param("b", Type::Number, false),
                overload_param("c", Type::Number, false),
            ],
            Type::Number,
        )],
    );
    package
        .declaration
        .values
        .get_mut("restBackedByLonger")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("a", Type::String, false),
                overload_param("r", Type::Array(Box::new(Type::String)), true),
            ],
            Type::String,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("a", Type::Number, false),
                overload_param("b", Type::Number, false),
            ],
            Type::Number,
        )],
    );
    package
        .declaration
        .values
        .get_mut("restBackedByNonRestSameArity")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("a", Type::String, false),
                overload_param("r", Type::Array(Box::new(Type::Number)), true),
            ],
            Type::String,
        ),
        vec![(
            no_gen(),
            vec![overload_param("a", Type::Number, false)],
            Type::Number,
        )],
    );

    let unseen_opt_ty = Type::Object {
        fields: BTreeMap::from([(
            "unseenOpt".to_string(),
            submilli_engine::ObjectField {
                ty: Type::Number,
                optional: false,
                readonly: false,
                method: false,
            },
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    package
        .declaration
        .values
        .get_mut("acceptObj")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("x", Type::String, false)],
            Type::String,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("x", Type::String, false),
                overload_param("opts", unseen_opt_ty, false),
            ],
            Type::String,
        )],
    );
    // Drop `{ unseenOpt: number }` from `package.shapes` so the consumer must
    // register `unseenOpt` and its getter name via `resolve_adapter_signatures`.
    package.declaration.shapes.retain(|shape| {
        !matches!(shape, submilli_engine::Shape::Object { fields, .. } if fields.contains_key("unseenOpt"))
    });

    let parse_1 = fn_ty(no_gen(), vec![Type::String], 0, Type::Number, false);
    let parse_2 = fn_ty(
        no_gen(),
        vec![Type::String, Type::Number],
        0,
        Type::Number,
        false,
    );
    let parse_inter = Type::intersection(vec![parse_1.clone(), parse_2.clone()]);
    let parse_alias = Type::Alias {
        mangled: submilli_engine::mangle::package_symbol("consumer", "ParseFn"),
        package: submilli_engine::Package("consumer".into()),
        name: "ParseFn".into(),
        args: vec![],
        ty: Box::new(parse_inter.clone()),
    };
    let format_str = fn_ty(no_gen(), vec![Type::String], 0, Type::Number, false);
    let format_num = fn_ty(no_gen(), vec![Type::Number], 0, Type::String, false);
    let format_inter = Type::intersection(vec![format_str.clone(), format_num.clone()]);
    let log_1 = fn_ty(no_gen(), vec![Type::String], 0, Type::Void, false);
    let log_2 = fn_ty(
        no_gen(),
        vec![Type::String, Type::Boolean],
        0,
        Type::String,
        false,
    );
    let log_inter = Type::intersection(vec![log_1.clone(), log_2.clone()]);
    let join_str = fn_ty(
        no_gen(),
        vec![Type::String, Type::Array(Box::new(Type::String))],
        0,
        Type::String,
        true,
    );
    let join_num = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Array(Box::new(Type::Number))],
        0,
        Type::Number,
        true,
    );
    let join_inter = Type::intersection(vec![join_str.clone(), join_num]);
    let join_str_4 = fn_ty(
        no_gen(),
        vec![Type::String, Type::String, Type::String, Type::String],
        0,
        Type::String,
        false,
    );
    let join_num_3 = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Number, Type::Number],
        0,
        Type::Number,
        false,
    );
    let mixed_str = fn_ty(no_gen(), vec![Type::String], 0, Type::String, false);
    let mixed_num_rest = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Array(Box::new(Type::Number))],
        0,
        Type::Number,
        true,
    );
    let mixed_num_3 = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Number, Type::Number],
        0,
        Type::Number,
        false,
    );
    let mixed_inter = Type::intersection(vec![mixed_str.clone(), mixed_num_rest]);
    let sum_2 = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Number],
        0,
        Type::Number,
        false,
    );
    let sum_3 = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Number, Type::Number],
        0,
        Type::Number,
        false,
    );
    let sum_inter = Type::intersection(vec![sum_2.clone(), sum_3.clone()]);
    let ignore_num = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Number],
        0,
        Type::Number,
        false,
    );
    let ignore_str = fn_ty(
        no_gen(),
        vec![Type::String, Type::String],
        0,
        Type::String,
        false,
    );
    let ignore_inter = Type::intersection(vec![ignore_num.clone(), ignore_str.clone()]);
    let zero_0 = fn_ty(no_gen(), vec![], 0, Type::Number, false);
    let zero_1 = fn_ty(no_gen(), vec![Type::Number], 0, Type::Number, false);
    let zero_inter = Type::intersection(vec![zero_0.clone(), zero_1.clone()]);
    let mismatch_str_rest = fn_ty(
        no_gen(),
        vec![Type::String, Type::Array(Box::new(Type::String))],
        0,
        Type::String,
        true,
    );
    let mismatch_str_1 = fn_ty(no_gen(), vec![Type::String], 0, Type::String, false);
    let mismatch_str_3 = fn_ty(
        no_gen(),
        vec![Type::String, Type::String, Type::String],
        0,
        Type::String,
        false,
    );
    let mismatch_num_3 = fn_ty(
        no_gen(),
        vec![Type::Number, Type::Number, Type::Number],
        0,
        Type::Number,
        false,
    );
    let mismatch_inter =
        Type::intersection(vec![mismatch_str_rest.clone(), mismatch_num_3.clone()]);
    let longer_inter = Type::intersection(vec![mismatch_str_rest, sum_2.clone()]);
    let same_arity_inter = Type::intersection(vec![
        fn_ty(
            no_gen(),
            vec![Type::String, Type::Array(Box::new(Type::Number))],
            0,
            Type::String,
            true,
        ),
        zero_1.clone(),
    ]);
    let parse_nullable = Type::union(vec![parse_inter.clone(), Type::Undefined]);
    let local_inter = Type::intersection(vec![parse_1.clone(), parse_2.clone()]);

    let pkg_sym = |name: &str| submilli_engine::mangle::package_symbol("@test/overloads", name);
    let consumer = r##"
        import { getParse } from "@test/overloads";

        function localOverload(text: string, radix?: number): number {
            const r = radix === undefined ? 10 : radix;
            return Number.parseInt(text, r) + 100;
        }

        function parseRefMarker(): unknown { return undefined; }
        function parseAliasRefMarker(): unknown { return undefined; }
        function parseNarrow1Marker(): (s: string) => number { return (_s: string) => 0; }
        function parseNarrow2Marker(): (s: string, r: number) => number { return (_s: string, _r: number) => 0; }
        function formatRefMarker(): unknown { return undefined; }
        function logRefMarker(): unknown { return undefined; }
        function joinRefMarker(): unknown { return undefined; }
        function joinNarrowStrMarker(): (sep: string, ...parts: string[]) => string {
            return (_sep: string, ..._parts: string[]) => "";
        }
        function joinNarrowFixed2Marker(): (sep: string, part: string) => string {
            return (_sep: string, _part: string) => "";
        }
        function nsParseRefMarker(): unknown { return undefined; }
        function mixedRestRefMarker(): unknown { return undefined; }
        function sumRefMarker(): unknown { return undefined; }
        function ignoreExtraRefMarker(): unknown { return undefined; }
        function zeroOrOneRefMarker(): unknown { return undefined; }
        function mismatchedRestRefMarker(): unknown { return undefined; }
        function restLongerRefMarker(): unknown { return undefined; }
        function restSameArityRefMarker(): unknown { return undefined; }
        function localRefMarker(): unknown { return undefined; }
        function localNarrow1Marker(): (s: string) => number { return (_s: string) => 0; }
        function acceptObjNarrowMarker(): (x: string) => string { return (_x: string) => ""; }
        function callAcceptObjSig(_f: unknown, _x: string, _opts: unknown): string { return ""; }

        class OptHolder {
            get unseenOpt(): number {
                return 7;
            }
        }

        function call1(_f: unknown, _a: string): number { return 0; }
        function call2(_f: unknown, _a: string, _b: number): number { return 0; }
        function callSig1(_f: unknown, _a: string): number { return 0; }
        function callSig2(_f: unknown, _a: string, _b: number): number { return 0; }
        function chainCall1(_f: unknown, _a: string): number | undefined { return undefined; }
        function chainCall2(_f: unknown, _a: string, _b: number): number | undefined { return undefined; }
        function chainSig1(_f: unknown, _a: string): number | undefined { return undefined; }
        function castFormatStr(_f: unknown): (s: string) => number { return (_s: string) => 0; }
        function castFormatNum(_f: unknown): (n: number) => string { return (_n: number) => ""; }
        function callLog1(_f: unknown, _m: string): void {}
        function callLog2(_f: unknown, _m: string, _e: boolean): string { return ""; }
        function callJoinStrCast(_f: unknown, _s: string, _a: string, _b: string, _c: string): string { return ""; }
        function callJoinNumCast(_f: unknown, _a: number, _b: number, _c: number): number { return 0; }
        function callJoinSig(_f: unknown, _a: string, _b: string, _c: string): string { return ""; }
        function callJoinSpreadSig(_f: unknown, _sep: string, _parts: string[]): string { return ""; }
        function chainJoinFixed2(_f: unknown, _sep: string, _part: string): string | undefined { return undefined; }
        function chainSum2(_f: unknown, _a: number, _b: number): number | undefined { return undefined; }
        function checkedMismatchCast(_v: unknown): unknown { return _v; }
        function checkedLongerCast(_v: unknown): unknown { return _v; }
        function checkedOptPrefixCast(_v: unknown): unknown { return _v; }
        function checkedSameArityCast(_v: unknown): unknown { return _v; }
        function callMixedStr(_f: unknown, _a: string): string { return ""; }
        function callMixedNum(_f: unknown, _a: number, _b: number, _c: number): number { return 0; }
        function callSum2(_f: unknown, _a: number, _b: number): number { return 0; }
        function callSum3(_f: unknown, _a: number, _b: number, _c: number): number { return 0; }
        function callIgnoreNum(_f: unknown, _a: number, _b: number): number { return 0; }
        function callIgnoreStr(_f: unknown, _a: string, _b: string): string { return ""; }
        function callZero0(_f: unknown): number { return 0; }
        function callZero1(_f: unknown, _x: number): number { return 0; }
        function callMismatchStr1(_f: unknown, _a: string): string { return ""; }
        function callMismatchStr3(_f: unknown, _a: string, _b: string, _c: string): string { return ""; }
        function callMismatchNum3(_f: unknown, _a: number, _b: number, _c: number): number { return 0; }
        function callMismatchSig(_f: unknown, _a: string, _b: string, _c: string): string { return ""; }
        function callLongerStr1(_f: unknown, _a: string): string { return ""; }
        function callLongerStr3(_f: unknown, _a: string, _b: string, _c: string): string { return ""; }
        function callLongerNum2(_f: unknown, _a: number, _b: number): number { return 0; }
        function callSameArityNum1(_f: unknown, _a: number): number { return 0; }
        function callSameAritySig(_f: unknown, _a: string, _b: number): string { return ""; }

        function main(): string {
            const f = parseRefMarker();
            const f2 = parseRefMarker();
            const fAlias = parseAliasRefMarker();
            const g: (s: string) => number = parseNarrow1Marker();
            const h: (s: string, r: number) => number = parseNarrow2Marker();
            const fmt = formatRefMarker();
            const fmt2 = formatRefMarker();
            const lg = logRefMarker();
            const jn = joinRefMarker();
            const jnStr: (sep: string, ...parts: string[]) => string = joinNarrowStrMarker();
            const jnFixed2: (sep: string, part: string) => string = joinNarrowFixed2Marker();
            const nsp = nsParseRefMarker();
            const nsp2 = nsParseRefMarker();
            const mx = mixedRestRefMarker();
            const sm = sumRefMarker();
            const ig = ignoreExtraRefMarker();
            const zo = zeroOrOneRefMarker();
            const mm = mismatchedRestRefMarker();
            const rl = restLongerRefMarker();
            const rsa = restSameArityRefMarker();
            const loc = localRefMarker();
            const loc1: (s: string) => number = localNarrow1Marker();

            // Identity, shared closure cache, and typeof
            assert(typeof f === "function", "typeof parse");
            assert(typeof fmt === "function", "typeof format");
            assert(typeof nsp === "function", "typeof ns.parse");
            assert(f === f2, "parse repeated read identity");
            assert(f === getParse(), "parse shared closure cache identity");
            assert(fAlias === f, "alias-typed parse identity");
            assert(g === f, "narrowed 1-arg parse identity");
            assert(h === f, "narrowed 2-arg parse identity");
            assert(fmt === fmt2, "format identity");
            assert(nsp === nsp2, "ns.parse identity");
            assert(loc === loc1, "local overload identity");

            // Cast + CallClosure, CallSignature, Alias, and OptionalChain
            assert(call1(f, "42") === 42, "parse cast 1-arg");
            assert(call1(fAlias, "42") === 42, "parse alias cast 1-arg");
            assert(call2(f, "ff", 16) === 255, "parse cast 2-arg");
            assert(g("100") === 100, "narrowed 1-arg call");
            assert(h("111", 2) === 7, "narrowed 2-arg call");
            assert(callSig1(f, "9") === 9, "parse CallSignature 1-arg");
            assert(callSig2(f, "10", 16) === 16, "parse CallSignature 2-arg");
            const none: unknown = undefined;
            assert(chainCall1(none, "42") === undefined, "optional chain Call on undefined");
            assert(chainCall1(f, "42") === 42, "optional chain Call 1-arg");
            assert(chainCall2(f, "37", 16) === 55, "optional chain Call 2-arg");
            assert(chainSig1(none, "42") === undefined, "optional chain CallSignature on undefined");
            assert(chainSig1(f, "42") === 42, "optional chain CallSignature 1-arg");

            // Callback passing to Array.prototype.map
            assert(["a", "bb", "ccc"].map(castFormatStr(fmt)).join(",") === "1,2,3", "map string overload");
            assert([1, 2].map(castFormatNum(fmt)).join(",") === "#1,#2", "map number overload");

            // Negative runtime casts (authored param types preserved for overloads)
            let badFormatThrew = false;
            try {
                const bad = (fmt as unknown) as () => number;
                bad();
            } catch (e: TypeError) {
                badFormatThrew = e.message.length > 0;
            }
            assert(badFormatThrew, "negative cast on format");

            let badNsThrew = false;
            try {
                const bad = (nsp as unknown) as () => number;
                bad();
            } catch (e: TypeError) {
                badNsThrew = e.message.length > 0;
            }
            assert(badNsThrew, "negative cast on ns.parse");

            // Void + value overloads
            callLog1(lg, "hello");
            assert(callLog2(lg, "world", true) === "echo:world:2", "void + value overloads");

            // Rest overloads (non-rest call cast, CallSignature, matching-rest narrow)
            assert(callJoinStrCast(jn, "-", "a", "b", "c") === "a-b-c", "join string cast");
            assert(callJoinNumCast(jn, 10, 2, 4) === 16, "join number cast");
            assert(callJoinSig(jn, "-", "p", "q") === "p-q", "join CallSignature");
            assert(callJoinSpreadSig(jn, "-", ["x", "y", "z"]) === "x-y-z", "join CallSignature spread");
            assert(chainJoinFixed2(jn, "-", "one") === "one", "optional chain Call on same-arity rest");
            assert(chainSum2(sm, 10, 15) === 25, "optional chain Call on shorter-arity rest");
            assert(jnStr("-", "x", "y") === "x-y", "join narrowed rest");
            assert(jnFixed2("-", "only") === "only", "join narrowed same-arity non-rest");

            // Namespace-nested overloaded function
            assert(call1(nsp, "41") === 42, "ns.parse cast 1-arg");
            assert(callSig1(nsp, "41") === 42, "ns.parse CallSignature 1-arg");

            // Mixed fixed + rest, rest impl for fixed overloads, shorter impl, 0/1-arity
            assert(callMixedStr(mx, "hi") === "hi:0", "mixedRest string overload");
            assert(callMixedNum(mx, 10, 2, 4) === 16, "mixedRest number rest overload");
            assert(callSum2(sm, 10, 19) === 29, "sum 2-arg");
            assert(callSum3(sm, 1, 2, 4) === 7, "sum 3-arg");
            assert(callIgnoreNum(ig, 6, 99) === 6, "ignoreExtra number");
            assert(callIgnoreStr(ig, "ok", "drop") === "ok", "ignoreExtra string");
            assert(callZero0(zo) === 99, "zeroOrOne 0-arg");
            assert(callZero1(zo, 41) === 42, "zeroOrOne 1-arg");

            // Mismatched-index rest overloads & rest overloads backed by longer/non-rest impls
            assert(callMismatchStr1(mm, "only") === "only", "mismatchedRest 1-arg");
            assert(callMismatchStr3(mm, "a", "b", "c") === "a,b,c", "mismatchedRest 3-arg string");
            assert(callMismatchNum3(mm, 1, 2, 3) === 6, "mismatchedRest 3-arg number");
            assert(callMismatchSig(mm, "p", "q", "r") === "p,q,r", "mismatchedRest CallSignature");
            assert(callLongerStr1(rl, "only") === "only|undefined|undefined", "restBackedByLonger 1-arg");
            assert(callLongerStr3(rl, "a", "b", "c") === "a|b|c", "restBackedByLonger 3-arg");
            assert(callLongerNum2(rl, 3, 4) === 7, "restBackedByLonger 2-arg");
            assert(callSameArityNum1(rsa, 32) === 42, "restBackedByNonRestSameArity 1-arg");
            assert(callSameAritySig(rsa, "k", 9) === "k:9", "restBackedByNonRestSameArity CallSignature");

            // Runtime checked casts on callable intersections with mismatched rest overloads
            const mmBox: unknown[] = [mm];
            const mmOut = checkedMismatchCast(mmBox[0]);
            assert(callMismatchStr1(mmOut, "via-cast") === "via-cast", "checked cast mismatchedRest");
            const rlOut = checkedLongerCast([rl][0]);
            assert(callLongerStr1(rlOut, "via-cast") === "via-cast|undefined|undefined", "checked cast restBackedByLonger");
            const rsaOut = checkedSameArityCast([rsa][0]);
            assert(callSameArityNum1(rsaOut, 5) === 15, "checked cast restBackedByNonRestSameArity");
            let badMismatchCastThrew = false;
            try {
                checkedMismatchCast(((_a: number, _b: number) => 0) as unknown);
            } catch (e: TypeError) {
                badMismatchCastThrew = e.message.length > 0;
            }
            assert(badMismatchCastThrew, "checked cast rejects 2-required-arg fn for mismatchedRest");
            const optPrefixOut = checkedOptPrefixCast([rl][0]);
            assert(callLongerStr1(optPrefixOut, "opt") === "opt|undefined|undefined", "checked cast optional-prefix rest ok");
            let badOptPrefixThrew = false;
            try {
                checkedOptPrefixCast(((_a: number, _b: number) => 0) as unknown);
            } catch (e: TypeError) {
                badOptPrefixThrew = e.message.length > 0;
            }
            assert(badOptPrefixThrew, "checked cast optional-prefix rest rejects 2-required-arg fn");

            // Local overloaded function read as value
            assert(call1(loc, "5") === 105, "local overload 1-arg");
            assert(call2(loc, "10", 16) === 116, "local overload 2-arg");
            assert(loc1("7") === 107, "local overload narrowed");

            // Overloaded function whose other overload takes an inline object shape
            // absent from `package.shapes` and consumer AST, plus getter-backed object
            const ao: (x: string) => string = acceptObjNarrowMarker();
            assert(ao("hi") === "hi:none", "acceptObj narrowed 1-arg");
            assert(callAcceptObjSig(ao, "hi", new OptHolder()) === "hi:7", "acceptObj getter-backed opts");

            return "ok";
        }
    "##;

    let output = run_overloads_consumer(
        consumer,
        Some(&package),
        false,
        |_| {},
        move |ast| {
            retype_locals(
                ast,
                &[
                    ("f", &parse_inter),
                    ("f2", &parse_inter),
                    ("fAlias", &parse_alias),
                    ("fmt", &format_inter),
                    ("fmt2", &format_inter),
                    ("lg", &log_inter),
                    ("jn", &join_inter),
                    ("nsp", &parse_inter),
                    ("nsp2", &parse_inter),
                    ("mx", &mixed_inter),
                    ("sm", &sum_inter),
                    ("ig", &ignore_inter),
                    ("zo", &zero_inter),
                    ("mm", &mismatch_inter),
                    ("rl", &longer_inter),
                    ("rsa", &same_arity_inter),
                    ("loc", &local_inter),
                    ("none", &parse_nullable),
                ],
            );
            let expr_ids: Vec<_> = ast.expr_ids().unwrap().collect();
            for id in expr_ids {
                let (kind, span) = {
                    let expr = ast.try_expr(id).unwrap();
                    (expr.kind.clone(), expr.span)
                };
                let TypedExprKind::Call { mangled, args, .. } = kind else {
                    continue;
                };
                match mangled.as_str() {
                    "main#parseRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("parse"),
                            "parse",
                            parse_inter.clone(),
                        );
                    }
                    "main#parseAliasRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("parse"),
                            "parse",
                            parse_alias.clone(),
                        );
                    }
                    "main#parseNarrow1Marker" => {
                        rewrite_function_ref(ast, id, pkg_sym("parse"), "parse", parse_1.clone());
                    }
                    "main#parseNarrow2Marker" => {
                        rewrite_function_ref(ast, id, pkg_sym("parse"), "parse", parse_2.clone());
                    }
                    "main#formatRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("format"),
                            "format",
                            format_inter.clone(),
                        );
                    }
                    "main#logRefMarker" => {
                        rewrite_function_ref(ast, id, pkg_sym("log"), "log", log_inter.clone());
                    }
                    "main#joinRefMarker" => {
                        rewrite_function_ref(ast, id, pkg_sym("join"), "join", join_inter.clone());
                    }
                    "main#joinNarrowStrMarker" => {
                        rewrite_function_ref(ast, id, pkg_sym("join"), "join", join_str.clone());
                    }
                    "main#joinNarrowFixed2Marker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("join"),
                            "join",
                            fn_ty(
                                no_gen(),
                                vec![Type::String, Type::String],
                                0,
                                Type::String,
                                false,
                            ),
                        );
                    }
                    "main#nsParseRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            ns_parse_mangled.clone(),
                            "parse",
                            parse_inter.clone(),
                        );
                    }
                    "main#mixedRestRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("mixedRest"),
                            "mixedRest",
                            mixed_inter.clone(),
                        );
                    }
                    "main#sumRefMarker" => {
                        rewrite_function_ref(ast, id, pkg_sym("sum"), "sum", sum_inter.clone());
                    }
                    "main#ignoreExtraRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("ignoreExtra"),
                            "ignoreExtra",
                            ignore_inter.clone(),
                        );
                    }
                    "main#zeroOrOneRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("zeroOrOne"),
                            "zeroOrOne",
                            zero_inter.clone(),
                        );
                    }
                    "main#mismatchedRestRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("mismatchedRest"),
                            "mismatchedRest",
                            mismatch_inter.clone(),
                        );
                    }
                    "main#restLongerRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("restBackedByLonger"),
                            "restBackedByLonger",
                            longer_inter.clone(),
                        );
                    }
                    "main#restSameArityRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("restBackedByNonRestSameArity"),
                            "restBackedByNonRestSameArity",
                            same_arity_inter.clone(),
                        );
                    }
                    "main#localRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            submilli_engine::mangle::package_symbol("main", "localOverload"),
                            "localOverload",
                            local_inter.clone(),
                        );
                    }
                    "main#localNarrow1Marker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            submilli_engine::mangle::package_symbol("main", "localOverload"),
                            "localOverload",
                            parse_1.clone(),
                        );
                    }
                    "main#acceptObjNarrowMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("acceptObj"),
                            "acceptObj",
                            fn_ty(no_gen(), vec![Type::String], 0, Type::String, false),
                        );
                    }
                    "main#callAcceptObjSig" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1], args[2]], vec![]);
                    }
                    "main#call1" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], parse_1.clone());
                    }
                    "main#call2" => {
                        rewrite_cast_call(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2]],
                            parse_2.clone(),
                        );
                    }
                    "main#callSig1" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1]], vec![]);
                    }
                    "main#callSig2" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1], args[2]], vec![]);
                    }
                    "main#chainCall1" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                            base: args[0],
                            parts: vec![TypedChainPart::Call {
                                args: vec![args[1]],
                                optional: true,
                                result_ty: Type::union(vec![Type::Number, Type::Undefined]),
                                union_signature: Some(parse_1.clone()),
                                span,
                            }],
                        };
                    }
                    "main#chainCall2" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                            base: args[0],
                            parts: vec![TypedChainPart::Call {
                                args: vec![args[1], args[2]],
                                optional: true,
                                result_ty: Type::union(vec![Type::Number, Type::Undefined]),
                                union_signature: Some(parse_2.clone()),
                                span,
                            }],
                        };
                    }
                    "main#chainSig1" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                            base: args[0],
                            parts: vec![TypedChainPart::MethodCall {
                                iface: submilli_engine::mangle::prelude("Object"),
                                member: submilli_engine::Member::CallSignature(span),
                                type_args: vec![],
                                args: vec![args[1]],
                                optional: true,
                                result_ty: Type::union(vec![Type::Number, Type::Undefined]),
                                span,
                            }],
                        };
                    }
                    "main#castFormatStr" => {
                        rewrite_unchecked_cast(ast, id, args[0], format_str.clone());
                    }
                    "main#castFormatNum" => {
                        rewrite_unchecked_cast(ast, id, args[0], format_num.clone());
                    }
                    "main#callLog1" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], log_1.clone());
                    }
                    "main#callLog2" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1], args[2]], log_2.clone());
                    }
                    "main#callJoinStrCast" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3], args[4]],
                        join_str_4.clone(),
                    ),
                    "main#callJoinNumCast" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3]],
                        join_num_3.clone(),
                    ),
                    "main#callJoinSig" => {
                        rewrite_call_signature(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2], args[3]],
                            vec![],
                        );
                    }
                    "main#callJoinSpreadSig" => {
                        ast.record_authored_arguments(
                            span,
                            vec![
                                TypedArrayElement::Value(args[1]),
                                TypedArrayElement::Spread(args[2]),
                            ],
                        );
                        rewrite_call_signature(ast, id, args[0], vec![args[1], args[2]], vec![]);
                    }
                    "main#chainJoinFixed2" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                            base: args[0],
                            parts: vec![TypedChainPart::Call {
                                args: vec![args[1], args[2]],
                                optional: true,
                                result_ty: Type::union(vec![Type::String, Type::Undefined]),
                                union_signature: Some(fn_ty(
                                    no_gen(),
                                    vec![Type::String, Type::String],
                                    0,
                                    Type::String,
                                    false,
                                )),
                                span,
                            }],
                        };
                    }
                    "main#chainSum2" => {
                        ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                            base: args[0],
                            parts: vec![TypedChainPart::Call {
                                args: vec![args[1], args[2]],
                                optional: true,
                                result_ty: Type::union(vec![Type::Number, Type::Undefined]),
                                union_signature: Some(sum_2.clone()),
                                span,
                            }],
                        };
                    }
                    "main#checkedMismatchCast" => {
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::Cast {
                            value: args[0],
                            target_ty: mismatch_inter.clone(),
                            check: Some(Box::new(mismatch_inter.clone())),
                        };
                        expr.ty = mismatch_inter.clone();
                    }
                    "main#checkedLongerCast" => {
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::Cast {
                            value: args[0],
                            target_ty: longer_inter.clone(),
                            check: Some(Box::new(longer_inter.clone())),
                        };
                        expr.ty = longer_inter.clone();
                    }
                    "main#checkedOptPrefixCast" => {
                        let opt_prefix_inter = Type::intersection(vec![
                            fn_ty(
                                no_gen(),
                                vec![
                                    Type::String,
                                    Type::String,
                                    Type::Array(Box::new(Type::String)),
                                ],
                                1,
                                Type::String,
                                true,
                            ),
                            sum_2.clone(),
                        ]);
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::Cast {
                            value: args[0],
                            target_ty: opt_prefix_inter.clone(),
                            check: Some(Box::new(opt_prefix_inter.clone())),
                        };
                        expr.ty = opt_prefix_inter;
                    }
                    "main#checkedSameArityCast" => {
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::Cast {
                            value: args[0],
                            target_ty: same_arity_inter.clone(),
                            check: Some(Box::new(same_arity_inter.clone())),
                        };
                        expr.ty = same_arity_inter.clone();
                    }
                    "main#callMixedStr" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], mixed_str.clone());
                    }
                    "main#callMixedNum" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3]],
                        mixed_num_3.clone(),
                    ),
                    "main#callSum2" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1], args[2]], sum_2.clone());
                    }
                    "main#callSum3" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3]],
                        sum_3.clone(),
                    ),
                    "main#callIgnoreNum" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2]],
                        ignore_num.clone(),
                    ),
                    "main#callIgnoreStr" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2]],
                        ignore_str.clone(),
                    ),
                    "main#callZero0" => rewrite_cast_call(ast, id, args[0], vec![], zero_0.clone()),
                    "main#callZero1" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], zero_1.clone());
                    }
                    "main#callMismatchStr1" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], mismatch_str_1.clone());
                    }
                    "main#callMismatchStr3" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3]],
                        mismatch_str_3.clone(),
                    ),
                    "main#callMismatchNum3" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3]],
                        mismatch_num_3.clone(),
                    ),
                    "main#callMismatchSig" => {
                        rewrite_call_signature(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2], args[3]],
                            vec![],
                        );
                    }
                    "main#callLongerStr1" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], mismatch_str_1.clone());
                    }
                    "main#callLongerStr3" => rewrite_cast_call(
                        ast,
                        id,
                        args[0],
                        vec![args[1], args[2], args[3]],
                        mismatch_str_3.clone(),
                    ),
                    "main#callLongerNum2" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1], args[2]], sum_2.clone());
                    }
                    "main#callSameArityNum1" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], zero_1.clone());
                    }
                    "main#callSameAritySig" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1], args[2]], vec![]);
                    }
                    _ => {}
                }
            }
        },
    );
    assert_eq!(output, "ok");

    // A standalone script narrowing a local generic overloaded function directly
    // to a non-generic overload must still allocate `$generic_environment`.
    let local_gen_script = r#"
        function localGen<T>(key: string, fallback?: string): T | string | undefined {
            if (fallback !== undefined) {
                return fallback + ":" + key;
            }
            return undefined;
        }
        function narrowMarker(): (k: string, f: string) => string {
            return (_k: string, _f: string) => "";
        }
        function main(): string {
            const g: (k: string, f: string) => string = narrowMarker();
            return g("k", "tag");
        }
    "#;
    let labeled_sig = fn_ty(
        no_gen(),
        vec![Type::String, Type::String],
        0,
        Type::String,
        false,
    );
    let local_gen_out = run_overloads_consumer(
        local_gen_script,
        None,
        false,
        |_| {},
        move |ast| {
            let expr_ids: Vec<_> = ast.expr_ids().unwrap().collect();
            for id in expr_ids {
                if let TypedExprKind::Call { mangled, .. } = &ast.try_expr(id).unwrap().kind
                    && mangled.as_str() == "main#narrowMarker"
                {
                    rewrite_function_ref(
                        ast,
                        id,
                        submilli_engine::mangle::package_symbol("main", "localGen"),
                        "localGen",
                        labeled_sig.clone(),
                    );
                }
            }
        },
    );
    assert_eq!(local_gen_out, "tag:k");

    // A function referenced directly at a function type with a rest parameter,
    // which declares none or another number of parameters before it, takes the
    // packed arguments one by one (SUB-1828).
    let rest_script = r#"
        function parseMarker(): (a: string, ...r: number[]) => number {
            return (_a: string, ..._r: number[]) => 0;
        }
        function sumMarker(): (a: number, ...r: number[]) => number {
            return (_a: number, ..._r: number[]) => 0;
        }
        function main(): string {
            const parse = parseMarker();
            const sum = sumMarker();
            return `${parse("12")} ${parse("11", 2, 3)} ${sum(1)} ${sum(1, 2, 3)}`;
        }
    "#;
    let rest_out = run_overloads_consumer(
        rest_script,
        Some(&package),
        false,
        |_| {},
        move |ast| {
            for id in ast.expr_ids().unwrap().collect::<Vec<_>>() {
                let (name, first) = match &ast.try_expr(id).unwrap().kind {
                    TypedExprKind::Call { mangled, .. } => match mangled.as_str() {
                        "main#parseMarker" => ("parse", Type::String),
                        "main#sumMarker" => ("sum", Type::Number),
                        _ => continue,
                    },
                    _ => continue,
                };
                let target = fn_ty(
                    no_gen(),
                    vec![first, Type::Array(Box::new(Type::Number))],
                    0,
                    Type::Number,
                    true,
                );
                rewrite_function_ref(ast, id, pkg_sym(name), name, target);
            }
        },
    );
    assert_eq!(rest_out, "12 3 1 6");

    // An oversized `RuntimeFunction.generic_count` from external metadata must
    // return a typed limit error without allocating.
    let mut bad_decl = package.declaration.clone();
    bad_decl
        .runtime_functions
        .get_mut(&pkg_sym("parse"))
        .unwrap()
        .generic_count = usize::MAX;
    let err_limit = codegen_overloads_error(
        "function main(): string { return \"\"; }",
        &bad_decl,
        |_| {},
    );
    assert!(
        matches!(err_limit, submilli_engine::CompilerFailure::Limit { .. }),
        "expected limit error for oversized generic_count, got {err_limit:?}"
    );

    // Host-style overloaded dependency (empty `runtime_functions` and empty
    // `shapes`) resolving its merged adapter signature for a narrowed 1-arg
    // `FunctionRef`.
    let mut host_dep = submilli_engine::PackageDeclaration::with_package("submilli:fake_host");
    let host_mangled = submilli_engine::mangle::package_symbol("submilli:fake_host", "askHost");
    let host_obj_inter = Type::intersection(vec![
        Type::Object {
            fields: BTreeMap::from([(
                "unseenHostOpt".to_string(),
                submilli_engine::ObjectField {
                    ty: Type::Number,
                    optional: false,
                    readonly: false,
                    method: false,
                },
            )]),
            index: None,
            more_indexes: Vec::new(),
        },
        Type::Object {
            fields: BTreeMap::from([(
                "unseenHostTag".to_string(),
                submilli_engine::ObjectField {
                    ty: Type::String,
                    optional: false,
                    readonly: false,
                    method: false,
                },
            )]),
            index: None,
            more_indexes: Vec::new(),
        },
    ]);
    host_dep.values.insert(
        "askHost".to_string(),
        submilli_engine::ValueSymbol {
            name: "askHost".to_string(),
            mangled_name: host_mangled.clone(),
            kind: overloaded_fn(
                (
                    no_gen(),
                    vec![overload_param("prompt", Type::String, false)],
                    Type::String,
                ),
                vec![(
                    no_gen(),
                    vec![
                        overload_param("prompt", Type::String, false),
                        overload_param("opts", host_obj_inter, false),
                    ],
                    Type::String,
                )],
            ),
            declaration_span: submilli_engine::Span::at(FileId(0)),
            type_only: false,
        },
    );
    let host_src = r#"
        function hostRefMarker(): (prompt: string) => string {
            return (_p: string) => "";
        }
        function main(): string {
            const f = hostRefMarker();
            return typeof f;
        }
    "#;
    codegen_overloads(host_src, &host_dep, move |ast| {
        let mut rewritten = 0usize;
        for id in ast.expr_ids().unwrap().collect::<Vec<_>>() {
            if let TypedExprKind::Call { mangled, .. } = &ast.try_expr(id).unwrap().kind
                && mangled.as_str() == "main#hostRefMarker"
            {
                rewrite_function_ref(
                    ast,
                    id,
                    host_mangled.clone(),
                    "askHost",
                    fn_ty(
                        GenericParameters::default(),
                        vec![Type::String],
                        0,
                        Type::String,
                        false,
                    ),
                );
                rewritten += 1;
            }
        }
        assert_eq!(rewritten, 1);
    })
    .expect("host overloaded FunctionRef with unseen intersected object param compiles");
}

#[test]
fn overloaded_stdlib_human_ask_as_value() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use submilli_engine::runtime::asks::{
        AnswerSpec, AnswerValue, AskError, AskProvider, QuestionOutcome, QuestionRequest,
    };
    use submilli_engine::runtime::durable::EffectId;
    use submilli_engine::runtime::security::{CheckOutcome, SecurityCheck};
    use submilli_engine::{GenericParameters, ValueKind};

    struct MockPerson;
    impl AskProvider for MockPerson {
        fn ask<'a>(
            &'a self,
            _effect_id: EffectId,
            request: &'a QuestionRequest,
        ) -> Pin<Box<dyn Future<Output = Result<QuestionOutcome, AskError>> + Send + 'a>> {
            let values = request
                .questions
                .iter()
                .map(|q| AnswerValue::Text {
                    text: format!("ans:{}", q.text()),
                })
                .collect();
            Box::pin(async move {
                Ok(QuestionOutcome::Answered(AnswerSpec {
                    values,
                    answered_by: "tester".into(),
                    answered_at_unix_ms: 1_765_065_600_000,
                }))
            })
        }
    }

    struct DeniesAdmin;
    impl SecurityCheck for DeniesAdmin {
        fn check(&self, _: &str, capability: &str, context: &serde_json::Value) -> CheckOutcome {
            if capability == "human.ask" && context["to"] == "admin" {
                return CheckOutcome::Deny {
                    rule: None,
                    reason: "admin blocked".into(),
                };
            }
            CheckOutcome::Allow { rule: None }
        }
    }

    let human = submilli_engine::runtime::stdlib_package_declarations()
        .into_iter()
        .find(|pkg| pkg.package_name == "submilli:human")
        .expect("submilli:human declared");
    let ask_sym = &human.values["ask"];
    let ValueKind::Function {
        params,
        ret,
        overloads,
        ..
    } = &ask_sym.kind
    else {
        panic!("ask is a function");
    };
    let no_gen = GenericParameters::default;
    let ask_single_2 = fn_ty(
        no_gen(),
        params.iter().map(|p| p.ty.clone()).collect(),
        1,
        ret.clone(),
        false,
    );
    let ask_single_1 = fn_ty(no_gen(), vec![params[0].ty.clone()], 0, ret.clone(), false);
    let ask_batch_2 = fn_ty(
        no_gen(),
        overloads[0].params.iter().map(|p| p.ty.clone()).collect(),
        1,
        overloads[0].ret.clone(),
        false,
    );
    let ask_inter = Type::intersection(vec![ask_single_2.clone(), ask_batch_2]);
    let ask_mangled = ask_sym.mangled_name.clone();

    let consumer = r#"
        import type { Answer, Answers, AskOptions, Question } from "submilli:human";

        function askRefMarker(): unknown { return undefined; }
        function callSingleOmitted(_f: unknown, _q: Question): Answer {
            return { answer: "text", text: "", answeredBy: "", answeredAt: "" };
        }
        function callSingleWithOpts(_f: unknown, _q: Question, _o: AskOptions): Answer {
            return { answer: "text", text: "", answeredBy: "", answeredAt: "" };
        }
        function callBatchSig(_f: unknown, _qs: Question[]): Answers {
            return { answers: [], answeredBy: "", answeredAt: "" };
        }

        function main(): string {
            const f = askRefMarker();
            const f2 = askRefMarker();
            assert(typeof f === "function", "typeof ask");
            assert(f === f2, "ask identity");

            const one = callSingleOmitted(f, { answer: "text", text: "Name?" });
            const oneText = one.answer === "text" ? one.text : "wrong";

            const batch = callBatchSig(f, [
                { answer: "text", text: "Q1" },
                { answer: "text", text: "Q2" },
            ]);
            const b0 = batch.answers[0].answer === "text" ? batch.answers[0].text : "wrong";
            const b1 = batch.answers[1].answer === "text" ? batch.answers[1].text : "wrong";

            let denied = false;
            try {
                callSingleWithOpts(f, { answer: "text", text: "Secret?" }, { to: "admin" });
            } catch (_e) {
                denied = true;
            }
            return [oneText, b0, b1, String(denied)].join("|");
        }
    "#;

    let output = run_overloads_consumer(
        consumer,
        None,
        true,
        |data| {
            data.ask_provider = Some(Arc::new(MockPerson));
            data.security_check = Arc::new(DeniesAdmin);
        },
        move |ast| {
            retype_locals(ast, &[("f", &ask_inter), ("f2", &ask_inter)]);
            let expr_ids: Vec<_> = ast.expr_ids().unwrap().collect();
            for id in expr_ids {
                let TypedExprKind::Call { mangled, args, .. } =
                    ast.try_expr(id).unwrap().kind.clone()
                else {
                    continue;
                };
                match mangled.as_str() {
                    "main#askRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            ask_mangled.clone(),
                            "ask",
                            ask_inter.clone(),
                        );
                    }
                    "main#callSingleOmitted" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], ask_single_1.clone());
                    }
                    "main#callSingleWithOpts" => {
                        rewrite_cast_call(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2]],
                            ask_single_2.clone(),
                        );
                    }
                    "main#callBatchSig" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1]], vec![]);
                    }
                    _ => {}
                }
            }
        },
    );
    assert_eq!(output, "ans:Name?|ans:Q1|ans:Q2|true");
}

#[test]
fn overloaded_generic_package_function_instantiation_and_call_signature() {
    use submilli_engine::{GenericParameters, ValueKind};

    let pkg_source = r#"
        import session from "submilli:session";

        export function load<T>(key: string, fallback?: string): T | string | undefined {
            if (typeof fallback === "string") {
                return fallback + ":" + key;
            }
            return session.get<T>(key);
        }

        export function loadSecondaryGeneric<T>(key: string, fallback?: string): T | string | undefined {
            if (fallback !== undefined) {
                return fallback + ":" + key;
            }
            return session.get<T>(key);
        }

        export function loadMulti<T>(key: string, suffix?: string): T | undefined {
            const full = suffix === undefined ? key : key + suffix;
            return session.get<T>(full);
        }

        export function pickOneOrTwo<T, U>(keyA: string, keyB?: string): T | string | undefined {
            if (keyB === "checkU") {
                const u = session.get<U>(keyA);
                return String(u);
            }
            if (keyB !== undefined) {
                const a = session.get<T>(keyA);
                const b = session.get<U>(keyB);
                return String(a) + "+" + String(b);
            }
            return session.get<T>(keyA);
        }

        export function hiddenGeneric<T>(key: string, tag?: string): T | string | undefined {
            if (tag !== undefined) {
                return tag + ":" + key;
            }
            return session.get<T>(key);
        }

        export function variadicLoad<T>(...args: unknown[]): T | string | undefined {
            const key = args[0] as string;
            if (args.length >= 3) {
                return String(args[2]) + ":" + key;
            }
            return session.get<T>(key);
        }

        export function getLoad(): <T>(key: string, fallback?: string) => T | string | undefined {
            return load;
        }

        export function getVariadicLoad(): <T>(...args: unknown[]) => T | string | undefined {
            return variadicLoad;
        }
    "#;
    let mut package = compile_overloads_package("@test/gen-overloads", pkg_source, true);

    let no_gen = GenericParameters::default;
    let t_gen = GenericParameters::unconstrained(vec!["T".into()]);
    let tu_gen = GenericParameters::unconstrained(vec!["T".into(), "U".into()]);
    let t_or_undef = Type::union(vec![Type::TypeVar("T".into()), Type::Undefined]);

    package.declaration.values.get_mut("load").unwrap().kind = overloaded_fn(
        (
            t_gen.clone(),
            vec![overload_param("key", Type::String, false)],
            t_or_undef.clone(),
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("key", Type::String, false),
                overload_param("fallback", Type::String, false),
            ],
            Type::String,
        )],
    );
    package
        .declaration
        .values
        .get_mut("loadSecondaryGeneric")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![
                overload_param("key", Type::String, false),
                overload_param("fallback", Type::String, false),
            ],
            Type::String,
        ),
        vec![(
            t_gen.clone(),
            vec![overload_param("key", Type::String, false)],
            t_or_undef.clone(),
        )],
    );
    package
        .declaration
        .values
        .get_mut("loadMulti")
        .unwrap()
        .kind = overloaded_fn(
        (
            t_gen.clone(),
            vec![overload_param("key", Type::String, false)],
            t_or_undef.clone(),
        ),
        vec![(
            t_gen.clone(),
            vec![
                overload_param("key", Type::String, false),
                overload_param("suffix", Type::String, false),
            ],
            t_or_undef.clone(),
        )],
    );
    package
        .declaration
        .values
        .get_mut("pickOneOrTwo")
        .unwrap()
        .kind = overloaded_fn(
        (
            t_gen.clone(),
            vec![overload_param("keyA", Type::String, false)],
            t_or_undef.clone(),
        ),
        vec![(
            tu_gen.clone(),
            vec![
                overload_param("keyA", Type::String, false),
                overload_param("keyB", Type::String, false),
            ],
            Type::String,
        )],
    );
    package
        .declaration
        .values
        .get_mut("hiddenGeneric")
        .unwrap()
        .kind = overloaded_fn(
        (
            no_gen(),
            vec![overload_param("key", Type::String, false)],
            Type::Unknown,
        ),
        vec![(
            no_gen(),
            vec![
                overload_param("key", Type::String, false),
                overload_param("tag", Type::String, false),
            ],
            Type::String,
        )],
    );
    package
        .declaration
        .values
        .get_mut("variadicLoad")
        .unwrap()
        .kind = overloaded_fn(
        (
            t_gen.clone(),
            vec![
                overload_param("key", Type::String, false),
                overload_param("mode", Type::String, false),
            ],
            t_or_undef.clone(),
        ),
        vec![(
            t_gen.clone(),
            vec![
                overload_param("key", Type::String, false),
                overload_param("mode", Type::String, false),
                overload_param("prefix", Type::String, false),
            ],
            Type::String,
        )],
    );

    let generic_sig = fn_ty(
        t_gen.clone(),
        vec![Type::String],
        0,
        t_or_undef.clone(),
        false,
    );
    let generic_sig_2 = fn_ty(
        t_gen.clone(),
        vec![Type::String, Type::String],
        0,
        t_or_undef.clone(),
        false,
    );
    let labeled_sig = fn_ty(
        no_gen(),
        vec![Type::String, Type::String],
        0,
        Type::String,
        false,
    );
    let pick_2_sig = fn_ty(
        tu_gen,
        vec![Type::String, Type::String],
        0,
        Type::String,
        false,
    );
    let load_inter = Type::intersection(vec![generic_sig.clone(), labeled_sig.clone()]);
    let secondary_inter = Type::intersection(vec![labeled_sig.clone(), generic_sig.clone()]);
    let multi_inter = Type::intersection(vec![generic_sig.clone(), generic_sig_2.clone()]);
    let pick_inter = Type::intersection(vec![generic_sig.clone(), pick_2_sig]);
    let hidden_1_sig = fn_ty(no_gen(), vec![Type::String], 0, Type::Unknown, false);
    let hidden_inter = Type::intersection(vec![hidden_1_sig.clone(), labeled_sig.clone()]);
    let variadic_inter = Type::intersection(vec![
        generic_sig_2,
        fn_ty(
            t_gen,
            vec![Type::String, Type::String, Type::String],
            0,
            Type::String,
            false,
        ),
    ]);

    // Mutate `getLoad` and `getVariadicLoad` return types to their callable
    // intersections so `no_local_ref_consumer` receives true callable intersections.
    if let ValueKind::Function { ret, .. } =
        &mut package.declaration.values.get_mut("getLoad").unwrap().kind
    {
        *ret = load_inter.clone();
    }
    if let ValueKind::Function { ret, .. } = &mut package
        .declaration
        .values
        .get_mut("getVariadicLoad")
        .unwrap()
        .kind
    {
        *ret = variadic_inter.clone();
    }

    let num_sig = fn_ty(
        no_gen(),
        vec![Type::String],
        0,
        Type::union(vec![Type::Number, Type::Undefined]),
        false,
    );
    let num_sig_2 = fn_ty(
        no_gen(),
        vec![Type::String, Type::String],
        0,
        Type::union(vec![Type::Number, Type::Undefined]),
        false,
    );
    let multi_num_inter = Type::intersection(vec![num_sig.clone(), num_sig_2.clone()]);
    let inst_obj_ty = Type::Object {
        fields: std::collections::BTreeMap::from([(
            "onlyInInstArg".to_string(),
            submilli_engine::ObjectField {
                ty: Type::Number,
                optional: false,
                readonly: false,
                method: false,
            },
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let inst_obj_sig = fn_ty(
        no_gen(),
        vec![Type::String],
        0,
        Type::union(vec![inst_obj_ty.clone(), Type::Undefined]),
        false,
    );
    let pkg_sym = |name: &str| submilli_engine::mangle::package_symbol("@test/gen-overloads", name);

    let consumer = r#"
        import session from "submilli:session";

        function loadRefMarker(): unknown { return undefined; }
        function narrowedLoadRefMarker(): unknown { return undefined; }
        function secondaryRefMarker(): unknown { return undefined; }
        function multiRefMarker(): unknown { return undefined; }
        function pickRefMarker(): unknown { return undefined; }
        function hiddenRefMarker(): unknown { return undefined; }
        function instNumberMarker(_f: unknown): (key: string) => number | undefined {
            return (_key: string) => undefined;
        }
        function instObjMarker(_f: unknown): (key: string) => unknown {
            return (_key: string) => undefined;
        }
        function instMultiNumberMarker(_f: unknown): unknown { return undefined; }
        function callGenericSigMarker(_f: unknown, _key: string): string | undefined {
            return undefined;
        }
        function callPick1SigMarker(_f: unknown, _keyA: string): number | undefined {
            return undefined;
        }
        function callPick1MissingUSigMarker(_f: unknown, _keyA: string, _keyB: string): string {
            return "";
        }
        function callPick2SigMarker(_f: unknown, _keyA: string, _keyB: string): string {
            return "";
        }
        function callLabeledMarker(_f: unknown, _key: string, _fallback: string): string {
            return "";
        }
        function callHidden1Marker(_f: unknown, _key: string): unknown {
            return undefined;
        }
        function callMulti1Marker(_f: unknown, _key: string): number | undefined {
            return undefined;
        }
        function callMulti2Marker(_f: unknown, _key: string, _suffix: string): number | undefined {
            return undefined;
        }

        function main(): string {
            session.set("n", 42);
            session.set("n2", 84);
            session.set("s", "hi");
            session.set("instOk", JSON.parse("{\"onlyInInstArg\":9}"));
            session.set("instBad", JSON.parse("{\"onlyInInstArg\":\"nope\"}"));

            // Callable intersection instantiation + closure::original through Array.map
            const f = loadRefMarker();
            const loadNumber: (key: string) => number | undefined = instNumberMarker(f);
            assert(loadNumber("n") === 42, "loadNumber ok");
            let numThrew = false;
            try { loadNumber("s"); } catch (_e) { numThrew = true; }
            assert(numThrew, "loadNumber rejects string");
            assert(["n"].map(loadNumber)[0] === 42, "map preserves bound type_args");
            let mappedBadThrew = false;
            try { ["s"].map(loadNumber); } catch (_e) { mappedBadThrew = true; }
            assert(mappedBadThrew, "map enforces bound type_args");

            // Directly narrowed generic FunctionRef instantiated -> map preserves type_args
            const nf = narrowedLoadRefMarker();
            const narrowedNum: (key: string) => number | undefined = instNumberMarker(nf);
            assert(["n"].map(narrowedNum)[0] === 42, "narrowed FunctionRef map ok");
            let narrowedBadThrew = false;
            try { ["s"].map(narrowedNum); } catch (_e) { narrowedBadThrew = true; }
            assert(narrowedBadThrew, "narrowed FunctionRef map rejects string");

            // GenericMethodCall with Member::CallSignature & non-generic overload
            assert(callGenericSigMarker(f, "s") === "hi", "GenericMethodCall CallSignature ok");
            let strThrew = false;
            try { callGenericSigMarker(f, "n"); } catch (_e) { strThrew = true; }
            assert(strThrew, "GenericMethodCall CallSignature rejects number");
            assert(callLabeledMarker(f, "k", "tag") === "tag:k", "non-generic overload");

            // Secondary-overload generic called untyped throws catchable TypeError
            const sf = secondaryRefMarker();
            let secondaryUntypedThrew = false;
            try {
                const untyped = (sf as unknown) as (key: string) => unknown;
                untyped("n");
            } catch (e: TypeError) {
                secondaryUntypedThrew = e.message.length > 0;
            }
            assert(secondaryUntypedThrew, "secondary generic untyped throws TypeError");

            // Multi-overload generic instantiated to Type::Intersection + unseen object field
            const mf = multiRefMarker();
            const mfNum = instMultiNumberMarker(mf);
            assert(callMulti1Marker(mfNum, "n") === 42, "instantiated intersection 1-arg");
            assert(callMulti2Marker(mfNum, "n", "2") === 84, "instantiated intersection 2-arg");
            let mBadThrew = false;
            try { callMulti1Marker(mfNum, "s"); } catch (_e) { mBadThrew = true; }
            assert(mBadThrew, "instantiated intersection rejects string");
            const loadObj = instObjMarker(mf);
            assert(JSON.stringify(loadObj("instOk")) === "{\"onlyInInstArg\":9}", "InstantiateFunction unseen object field ok");
            let instObjBadThrew = false;
            try { loadObj("instBad"); } catch (_e) { instObjBadThrew = true; }
            assert(instObjBadThrew, "InstantiateFunction unseen object field rejects wrong type");

            // Differing generic counts (<T> vs <T, U>): 1 type arg pads U with poisoned descriptor
            const pf = pickRefMarker();
            assert(callPick1SigMarker(pf, "n") === 42, "pickOneOrTwo 1-type-arg ok");
            assert(callPick2SigMarker(pf, "n", "s") === "42+hi", "pickOneOrTwo 2-type-arg ok");
            let missingUThrew = false;
            try {
                callPick1MissingUSigMarker(pf, "n", "checkU");
            } catch (e: TypeError) {
                missingUThrew = e.message.length > 0;
            }
            assert(missingUThrew, "pickOneOrTwo missing U throws catchable TypeError");

            // Implementation declares more generics than its public overloads (generic_count = 1)
            const hf = hiddenRefMarker();
            assert(callLabeledMarker(hf, "k", "h") === "h:k", "hiddenGeneric 2-arg ok");
            let hiddenThrew = false;
            try {
                callHidden1Marker(hf, "n");
            } catch (e: TypeError) {
                hiddenThrew = e.message.length > 0;
            }
            assert(hiddenThrew, "hiddenGeneric untyped throws catchable TypeError");

            return "ok";
        }
    "#;

    let output = run_overloads_consumer(consumer, Some(&package), true, install_session_kv, {
        let load_inter = load_inter.clone();
        let generic_sig = generic_sig.clone();
        move |ast| {
            retype_locals(
                ast,
                &[
                    ("f", &load_inter),
                    ("nf", &generic_sig),
                    ("sf", &secondary_inter),
                    ("mf", &multi_inter),
                    ("mfNum", &multi_num_inter),
                    ("pf", &pick_inter),
                    ("hf", &hidden_inter),
                ],
            );
            let expr_ids: Vec<_> = ast.expr_ids().unwrap().collect();
            for id in expr_ids {
                let TypedExprKind::Call { mangled, args, .. } =
                    ast.try_expr(id).unwrap().kind.clone()
                else {
                    continue;
                };
                match mangled.as_str() {
                    "main#loadRefMarker" => {
                        rewrite_function_ref(ast, id, pkg_sym("load"), "load", load_inter.clone());
                    }
                    "main#narrowedLoadRefMarker" => {
                        rewrite_function_ref(ast, id, pkg_sym("load"), "load", generic_sig.clone());
                    }
                    "main#secondaryRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("loadSecondaryGeneric"),
                            "loadSecondaryGeneric",
                            secondary_inter.clone(),
                        );
                    }
                    "main#multiRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("loadMulti"),
                            "loadMulti",
                            multi_inter.clone(),
                        );
                    }
                    "main#pickRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("pickOneOrTwo"),
                            "pickOneOrTwo",
                            pick_inter.clone(),
                        );
                    }
                    "main#hiddenRefMarker" => {
                        rewrite_function_ref(
                            ast,
                            id,
                            pkg_sym("hiddenGeneric"),
                            "hiddenGeneric",
                            hidden_inter.clone(),
                        );
                    }
                    "main#instNumberMarker" => {
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::InstantiateFunction {
                            value: args[0],
                            type_args: vec![Type::Number],
                        };
                        expr.ty = num_sig.clone();
                    }
                    "main#instObjMarker" => {
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::InstantiateFunction {
                            value: args[0],
                            type_args: vec![inst_obj_ty.clone()],
                        };
                        expr.ty = inst_obj_sig.clone();
                    }
                    "main#instMultiNumberMarker" => {
                        let expr = ast.try_expr_mut(id).unwrap();
                        expr.kind = TypedExprKind::InstantiateFunction {
                            value: args[0],
                            type_args: vec![Type::Number],
                        };
                        expr.ty = multi_num_inter.clone();
                    }
                    "main#callGenericSigMarker" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1]], vec![Type::String]);
                    }
                    "main#callPick1SigMarker" => {
                        rewrite_call_signature(ast, id, args[0], vec![args[1]], vec![Type::Number]);
                    }
                    "main#callPick1MissingUSigMarker" => {
                        rewrite_call_signature(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2]],
                            vec![Type::Number],
                        );
                    }
                    "main#callPick2SigMarker" => {
                        rewrite_call_signature(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2]],
                            vec![Type::Number, Type::String],
                        );
                    }
                    "main#callLabeledMarker" => {
                        rewrite_cast_call(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2]],
                            labeled_sig.clone(),
                        );
                    }
                    "main#callHidden1Marker" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], hidden_1_sig.clone());
                    }
                    "main#callMulti1Marker" => {
                        rewrite_cast_call(ast, id, args[0], vec![args[1]], num_sig.clone());
                    }
                    "main#callMulti2Marker" => {
                        rewrite_cast_call(
                            ast,
                            id,
                            args[0],
                            vec![args[1], args[2]],
                            num_sig_2.clone(),
                        );
                    }
                    _ => {}
                }
            }
        }
    });
    assert_eq!(output, "ok");

    // Consumer with NO local `FunctionRef` and NO `InstantiateFunction`:
    // 1) receives `load` typed as `load_inter` from `getLoad()` and calls it
    //    with an object-shape `type_args` whose field `onlyInTypeArg` never
    //    appears in any consumer literal (seeded via `JSON.parse`);
    // 2) receives `variadicLoad` (physical arity 1, overloads arities 2 & 3)
    //    typed as `variadic_inter` from `getVariadicLoad()` and rebinds it via
    //    `GenericMethodCall(CallSignature)`.
    let no_local_ref_consumer = r#"
        import session from "submilli:session";
        import { getLoad, getVariadicLoad } from "@test/gen-overloads";

        function callObjMarker(_f: unknown, _key: string): unknown { return undefined; }
        function chainStrMarker(_f: unknown, _key: string): string | undefined { return undefined; }
        function callVariadicMarker(_f: unknown, _key: string, _mode: string): number | undefined {
            return undefined;
        }

        function main(): string {
            session.set("obj", JSON.parse("{\"onlyInTypeArg\":7}"));
            session.set("badObj", JSON.parse("{\"onlyInTypeArg\":\"oops\"}"));
            session.set("s", "hello");
            session.set("n", 42);

            const f = getLoad();
            const okObj = callObjMarker(f, "obj");
            assert(JSON.stringify(okObj) === "{\"onlyInTypeArg\":7}", "unseen type_arg field ok");
            let badObjThrew = false;
            try { callObjMarker(f, "badObj"); } catch (_e) { badObjThrew = true; }
            assert(badObjThrew, "unseen type_arg field rejects wrong type");
            assert(chainStrMarker(f, "s") === "hello", "optional chain CallSignature ok");
            const none: unknown = undefined;
            assert(chainStrMarker(none, "s") === undefined, "optional chain CallSignature undefined");

            const vf = getVariadicLoad();
            assert(callVariadicMarker(vf, "n", "get") === 42, "variadic generic rebind ok");
            let badVariadicThrew = false;
            try { callVariadicMarker(vf, "s", "get"); } catch (_e) { badVariadicThrew = true; }
            assert(badVariadicThrew, "variadic generic rebind enforces type");
            return "ok";
        }
    "#;
    let obj_type_arg = Type::Object {
        fields: std::collections::BTreeMap::from([(
            "onlyInTypeArg".to_string(),
            submilli_engine::ObjectField {
                ty: Type::Number,
                optional: false,
                readonly: false,
                method: false,
            },
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let no_ref_out = run_overloads_consumer(
        no_local_ref_consumer,
        Some(&package),
        true,
        install_session_kv,
        {
            let load_inter = load_inter.clone();
            move |ast| {
                retype_locals(ast, &[("f", &load_inter), ("vf", &variadic_inter)]);
                let expr_ids: Vec<_> = ast.expr_ids().unwrap().collect();
                for id in expr_ids {
                    let (kind, span) = {
                        let expr = ast.try_expr(id).unwrap();
                        (expr.kind.clone(), expr.span)
                    };
                    let TypedExprKind::Call { mangled, args, .. } = kind else {
                        continue;
                    };
                    match mangled.as_str() {
                        "main#callObjMarker" => {
                            rewrite_call_signature(
                                ast,
                                id,
                                args[0],
                                vec![args[1]],
                                vec![obj_type_arg.clone()],
                            );
                        }
                        "main#chainStrMarker" => {
                            ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                                base: args[0],
                                parts: vec![submilli_engine::TypedChainPart::MethodCall {
                                    iface: submilli_engine::mangle::prelude("Object"),
                                    member: submilli_engine::Member::CallSignature(span),
                                    type_args: vec![Type::String],
                                    args: vec![args[1]],
                                    optional: true,
                                    result_ty: Type::union(vec![Type::String, Type::Undefined]),
                                    span,
                                }],
                            };
                        }
                        "main#callVariadicMarker" => {
                            rewrite_call_signature(
                                ast,
                                id,
                                args[0],
                                vec![args[1], args[2]],
                                vec![Type::Number],
                            );
                        }
                        _ => {}
                    }
                }
            }
        },
    );
    assert_eq!(no_ref_out, "ok");

    // Cross-package narrowing & widened-parameter instantiation:
    // 1) `@test/gen-narrower` has NO dependency on `@test/gen-overloads`, NO
    //    `FunctionRef`, NO `InstantiateFunction`, and NO generic call:
    //    - `narrow` narrows `load_inter` via `Cast { check: None }`
    //    - `bridge` coerces `load_inter | secondary_inter` (union, no `Cast`)
    //      into `<T>(key: string) => T | undefined`.
    // 2) `@test/gen-instantiator` takes a widened `<T>(key: string) => T | undefined`
    //    parameter and instantiates it with `[number]`, called with `getLoad()`
    //    (physical arity 2) so `emit_instantiation` handles `value_ty == Unknown`.
    let narrower_source = r#"
        function castMarker(_f: unknown): unknown { return _f; }
        /**
         * Narrows an overloaded generic function to its 1-arg signature.
         * @param f The overloaded generic function value.
         * @returns The narrowed function value.
         */
        export function narrow(f: unknown): unknown {
            return castMarker(f);
        }
        /**
         * Coerces a union of generic callable intersections to a generic function slot.
         * @param u The union-typed generic callable value.
         * @returns The narrowed generic function value.
         */
        export function bridge(u: unknown): unknown {
            return u;
        }
    "#;
    let instantiator_source = r#"
        function instMarker(_f: unknown): (key: string) => number | undefined {
            return (_key: string) => undefined;
        }
        /**
         * Instantiates a widened generic function parameter with `number`.
         * @param f The generic function parameter.
         * @returns The instantiated function value.
         */
        export function instantiate(f: unknown): (key: string) => number | undefined {
            return instMarker(f);
        }
    "#;
    let narrower_consumer = r#"
        import session from "submilli:session";
        import { getLoad } from "@test/gen-overloads";
        import { bridge, narrow } from "@test/gen-narrower";
        import { instantiate } from "@test/gen-instantiator";
        import { instantiateSolo } from "@test/gen-instantiator-solo";

        function callNarrowedNum(_f: unknown, _key: string): number | undefined {
            return undefined;
        }
        function callNarrowedObj(_f: unknown, _key: string): unknown {
            return undefined;
        }

        function main(): string {
            session.set("n", 42);
            session.set("s", "hi");
            session.set("ccOk", JSON.parse("{\"onlyInCallClosureArg\":5}"));
            session.set("ccBad", JSON.parse("{\"onlyInCallClosureArg\":\"bad\"}"));
            const f = narrow(getLoad());
            assert(callNarrowedNum(f, "n") === 42, "cross-package narrowed generic ok");
            let badThrew = false;
            try {
                callNarrowedNum(f, "s");
            } catch (_e) {
                badThrew = true;
            }
            assert(badThrew, "cross-package narrowed generic enforces type");
            assert(
                JSON.stringify(callNarrowedObj(f, "ccOk")) === "{\"onlyInCallClosureArg\":5}",
                "CallClosure unseen object type_arg ok",
            );
            let badCcObjThrew = false;
            try {
                callNarrowedObj(f, "ccBad");
            } catch (_e) {
                badCcObjThrew = true;
            }
            assert(badCcObjThrew, "CallClosure unseen object type_arg enforces type");

            const b = bridge(getLoad());
            assert(callNarrowedNum(b, "n") === 42, "cross-package union bridge generic ok");
            let badBridgeThrew = false;
            try {
                callNarrowedNum(b, "s");
            } catch (_e) {
                badBridgeThrew = true;
            }
            assert(badBridgeThrew, "cross-package union bridge generic enforces type");

            const instFn = instantiate(getLoad());
            assert(instFn("n") === 42, "widened parameter InstantiateFunction ok");
            assert(["n"].map(instFn)[0] === 42, "widened parameter InstantiateFunction map ok");
            let badInstThrew = false;
            try {
                instFn("s");
            } catch (_e) {
                badInstThrew = true;
            }
            assert(badInstThrew, "widened parameter InstantiateFunction enforces type");

            const instViaNarrow = instantiate(narrow(getLoad()));
            assert(instViaNarrow("n") === 42, "widened narrowed-adapter InstantiateFunction ok");
            let badInstNarrowThrew = false;
            try {
                instViaNarrow("s");
            } catch (_e) {
                badInstNarrowThrew = true;
            }
            assert(badInstNarrowThrew, "widened narrowed-adapter InstantiateFunction enforces type");

            // `@test/gen-instantiator-solo` has NO dependency on `@test/gen-overloads`,
            // so its `emit_rebind_erased_closure` hits the `matched == 0` outer-adapter
            // fallback when instantiating `narrow(getLoad())`.
            const instSolo = instantiateSolo(narrow(getLoad()));
            assert(instSolo("n") === 42, "solo instantiator fallback ok");
            let badInstSoloThrew = false;
            try {
                instSolo("s");
            } catch (_e) {
                badInstSoloThrew = true;
            }
            assert(badInstSoloThrew, "solo instantiator fallback enforces type");
            return "ok";
        }
    "#;
    let cross_narrow_out = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn({
            let gen_pkg_decl = package.declaration.clone();
            let gen_pkg_wasm = package.wasm.clone();
            let gen_pkg_type_info = package.type_info.clone();
            let load_inter_clone = load_inter.clone();
            let union_inter_clone = Type::union(vec![
                load_inter.clone(),
                Type::intersection(vec![
                    fn_ty(
                        no_gen(),
                        vec![Type::String, Type::String],
                        0,
                        Type::String,
                        false,
                    ),
                    generic_sig.clone(),
                ]),
            ]);
            let generic_sig_clone = generic_sig.clone();
            let num_sig_clone = fn_ty(
                no_gen(),
                vec![Type::String],
                0,
                Type::union(vec![Type::Number, Type::Undefined]),
                false,
            );
            move || {
                let (prelude, host, internal) =
                    submilli_engine::runtime::prelude::cached_runtime_package_declarations();
                let stdlib = submilli_engine::runtime::stdlib_package_declarations();
                let stdlib_refs: Vec<_> = stdlib.iter().collect();
                let runtime_deps: Vec<_> = prelude
                    .iter()
                    .chain(host)
                    .chain(internal)
                    .chain(stdlib.iter())
                    .collect();

                let narrower_mods = [submilli_engine::compile::PackageSourceModule {
                    path: submilli_engine::ModulePath::from("lib"),
                    source: narrower_source,
                }];
                let (mut mid_ast, mid_diags) =
                    submilli_engine::compile::typecheck_package_to_typed_ast(
                        "@test/gen-narrower",
                        submilli_engine::ModulePath::from("lib"),
                        &narrower_mods,
                    );
                assert!(mid_diags.is_empty(), "{mid_diags:?}");
                for f in &mut mid_ast.functions {
                    match f.name.name.as_str() {
                        "narrow" => {
                            f.params[0].ty = load_inter_clone.clone();
                            f.return_type = generic_sig_clone.clone();
                        }
                        "bridge" => {
                            f.params[0].ty = union_inter_clone.clone();
                            f.return_type = generic_sig_clone.clone();
                        }
                        _ => {}
                    }
                }
                for id in mid_ast.expr_ids().unwrap().collect::<Vec<_>>() {
                    let expr = mid_ast.try_expr_mut(id).unwrap();
                    if let TypedExprKind::LocalRef { ident, .. } = &expr.kind {
                        match ident.name.as_str() {
                            "f" => expr.ty = load_inter_clone.clone(),
                            "u" => expr.ty = union_inter_clone.clone(),
                            _ => {}
                        }
                    }
                }
                let mut cast_rewritten = 0usize;
                for id in mid_ast.expr_ids().unwrap().collect::<Vec<_>>() {
                    if let TypedExprKind::Call { mangled, args, .. } =
                        mid_ast.try_expr(id).unwrap().kind.clone()
                        && mangled.as_str().ends_with("#castMarker")
                    {
                        rewrite_unchecked_cast(
                            &mut mid_ast,
                            id,
                            args[0],
                            generic_sig_clone.clone(),
                        );
                        cast_rewritten += 1;
                    }
                }
                assert_eq!(cast_rewritten, 1);
                let mut mid_decl = submilli_engine::PackageDeclaration::from_typed_ast(&mid_ast);
                let mid_ast =
                    submilli_engine::desugar(submilli_engine::capture(mid_ast).unwrap(), FileId(0))
                        .unwrap();
                let (mid_sources, _) =
                    submilli_engine::Sources::single("lib.ts", narrower_source).unwrap();
                let mid_gen = submilli_engine::codegen::codegen_package_with_type_info(
                    &mid_sources,
                    FileId(0),
                    &mid_ast,
                    &runtime_deps,
                )
                .unwrap();
                mid_decl.runtime_functions = mid_gen.runtime_functions;
                mid_decl.runtime_globals = mid_gen.runtime_globals;
                mid_decl.closure_caches = mid_gen.closure_caches;

                let build_instantiator = |pkg_name: &str,
                                          fn_name: &str,
                                          source: &str,
                                          deps: &[&submilli_engine::PackageDeclaration]|
                 -> (
                    submilli_engine::PackageDeclaration,
                    submilli_engine::codegen::GeneratedModule,
                ) {
                    let mods = [submilli_engine::compile::PackageSourceModule {
                        path: submilli_engine::ModulePath::from("lib"),
                        source,
                    }];
                    let (mut ast, diags) = submilli_engine::compile::typecheck_package_to_typed_ast(
                        pkg_name,
                        submilli_engine::ModulePath::from("lib"),
                        &mods,
                    );
                    assert!(diags.is_empty(), "{diags:?}");
                    for f in &mut ast.functions {
                        if f.name.name == fn_name {
                            f.params[0].ty = generic_sig_clone.clone();
                        }
                    }
                    for id in ast.expr_ids().unwrap().collect::<Vec<_>>() {
                        let expr = ast.try_expr_mut(id).unwrap();
                        if let TypedExprKind::LocalRef { ident, .. } = &expr.kind
                            && ident.name == "f"
                        {
                            expr.ty = generic_sig_clone.clone();
                        }
                    }
                    let mut rewritten = 0usize;
                    for id in ast.expr_ids().unwrap().collect::<Vec<_>>() {
                        if let TypedExprKind::Call { mangled, args, .. } =
                            ast.try_expr(id).unwrap().kind.clone()
                            && mangled.as_str().ends_with("#instMarker")
                        {
                            let expr = ast.try_expr_mut(id).unwrap();
                            expr.kind = TypedExprKind::InstantiateFunction {
                                value: args[0],
                                type_args: vec![Type::Number],
                            };
                            expr.ty = num_sig_clone.clone();
                            rewritten += 1;
                        }
                    }
                    assert_eq!(rewritten, 1);
                    let mut decl = submilli_engine::PackageDeclaration::from_typed_ast(&ast);
                    let ast =
                        submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                            .unwrap();
                    let (sources, _) = submilli_engine::Sources::single("lib.ts", source).unwrap();
                    let generated = submilli_engine::codegen::codegen_package_with_type_info(
                        &sources,
                        FileId(0),
                        &ast,
                        deps,
                    )
                    .unwrap();
                    decl.runtime_functions = generated.runtime_functions.clone();
                    decl.runtime_globals = generated.runtime_globals.clone();
                    decl.closure_caches = generated.closure_caches.clone();
                    if let ValueKind::Function { params, .. } =
                        &mut decl.values.get_mut(fn_name).unwrap().kind
                    {
                        params[0].ty = Type::Unknown;
                    }
                    (decl, generated)
                };

                let inst_deps: Vec<_> = runtime_deps
                    .iter()
                    .copied()
                    .chain(std::iter::once(&gen_pkg_decl))
                    .collect();
                let (inst_decl, inst_gen) = build_instantiator(
                    "@test/gen-instantiator",
                    "instantiate",
                    instantiator_source,
                    &inst_deps,
                );
                // Independent instantiator with NO dependency on `@test/gen-overloads`,
                // so it only knows `$closure_1` and exercises `matched == 0` fallback.
                let solo_source = instantiator_source.replace("instantiate(", "instantiateSolo(");
                let (solo_decl, solo_gen) = build_instantiator(
                    "@test/gen-instantiator-solo",
                    "instantiateSolo",
                    &solo_source,
                    &runtime_deps,
                );

                let app_pkg_deps = [&gen_pkg_decl, &mid_decl, &inst_decl, &solo_decl];
                let mut request = submilli_engine::script_request(&stdlib_refs);
                request.dependencies = &app_pkg_deps;
                let checked = submilli_engine::FrontEnd::parse_script(
                    &submilli_engine::EngineFrontEnd,
                    narrower_consumer.to_string(),
                    FileId(0),
                )
                .check(&request)
                .unwrap();
                assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
                let mut app_ast = checked.typed_ast;
                retype_locals(
                    &mut app_ast,
                    &[("f", &generic_sig_clone), ("b", &generic_sig_clone)],
                );
                let cc_obj_ty = Type::Object {
                    fields: std::collections::BTreeMap::from([(
                        "onlyInCallClosureArg".to_string(),
                        submilli_engine::ObjectField {
                            ty: Type::Number,
                            optional: false,
                            readonly: false,
                            method: false,
                        },
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                };
                for id in app_ast.expr_ids().unwrap().collect::<Vec<_>>() {
                    if let TypedExprKind::Call { mangled, args, .. } =
                        app_ast.try_expr(id).unwrap().kind.clone()
                    {
                        match mangled.as_str() {
                            "main#callNarrowedNum" => {
                                app_ast.try_expr_mut(id).unwrap().kind =
                                    TypedExprKind::CallClosure {
                                        callee: args[0],
                                        receiver: None,
                                        args: vec![args[1]],
                                        type_args: vec![Type::Number],
                                    };
                            }
                            "main#callNarrowedObj" => {
                                app_ast.try_expr_mut(id).unwrap().kind =
                                    TypedExprKind::CallClosure {
                                        callee: args[0],
                                        receiver: None,
                                        args: vec![args[1]],
                                        type_args: vec![cc_obj_ty.clone()],
                                    };
                            }
                            _ => {}
                        }
                    }
                }
                let app_ast =
                    submilli_engine::desugar(submilli_engine::capture(app_ast).unwrap(), FileId(0))
                        .unwrap();
                let all_deps: Vec<_> = runtime_deps
                    .into_iter()
                    .chain(app_pkg_deps.iter().copied())
                    .collect();
                let app_gen = submilli_engine::codegen::codegen_with_type_info(
                    narrower_consumer,
                    "cross-narrow.ts",
                    FileId(0),
                    &app_ast,
                    &all_deps,
                )
                .unwrap();
                let cfg = RuntimeConfig::default();
                let engine = cfg.engine().unwrap();
                let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
                install_session_kv(&mut data);
                data.install_type_info(app_gen.type_info);
                let mut store = cfg.store_async(&engine, data).unwrap();
                let mut linker = wasmtime::Linker::new(&engine);
                let gen_mod = wasmtime::Module::new(&engine, &gen_pkg_wasm).unwrap();
                let mid_mod = wasmtime::Module::new(&engine, &mid_gen.wasm).unwrap();
                let inst_mod = wasmtime::Module::new(&engine, &inst_gen.wasm).unwrap();
                let solo_mod = wasmtime::Module::new(&engine, &solo_gen.wasm).unwrap();
                pollster::block_on(async {
                    submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                        .await
                        .unwrap();
                    submilli_engine::runtime::install_package_modules_async(
                        &mut linker,
                        &mut store,
                        &[
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &gen_mod,
                                declaration: &gen_pkg_decl,
                                type_info: &gen_pkg_type_info,
                            },
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &mid_mod,
                                declaration: &mid_decl,
                                type_info: &mid_gen.type_info,
                            },
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &inst_mod,
                                declaration: &inst_decl,
                                type_info: &inst_gen.type_info,
                            },
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &solo_mod,
                                declaration: &solo_decl,
                                type_info: &solo_gen.type_info,
                            },
                        ],
                    )
                    .await
                    .unwrap();
                    let app_mod = wasmtime::Module::new(&engine, &app_gen.wasm).unwrap();
                    let inst =
                        submilli_engine::instantiate_program_async(&linker, &mut store, &app_mod)
                            .await
                            .unwrap();
                    submilli_engine::dispatch_main_async(&mut store, &inst)
                        .await
                        .unwrap()
                        .unwrap()
                })
            }
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(cross_narrow_out, "ok");
}

#[test]
fn direct_calls_of_overloads_unlike_the_implementation() {
    let source = r##"
        export function parse(text: string, radix?: number): number {
            return Number.parseInt(text, radix ?? 10);
        }

        export function parseIn(text: string, radix: number = 10): number {
            return Number.parseInt(text, radix);
        }

        export function none(a?: string, b?: boolean): string {
            return `${a}|${b}`;
        }

        export function log(text: string, times?: number): void {
            console.log(text, times);
        }

        export function first(text: string): string {
            return text;
        }

        export function rest(a: string, ...items: (string | number)[]): string {
            return `${a}:${items.join(",")}`;
        }

        export function later(a: string, b?: string | number, ...items: string[]): string {
            return `${a}:${b}:${items.join(",")}`;
        }

        export function fixed(a: string, b?: string | number, c?: string): string {
            return `${a}:${b}:${c}`;
        }

        export function box<T>(value: T, times?: number): T[] {
            const out: T[] = [];
            for (let i = 0; i < (times ?? 1); i++) out.push(value);
            return out;
        }

        export function pair<T>(value: T, other?: T): string {
            return `${typeof value}|${typeof other}`;
        }

        export function gather<T>(value: T, ...others: T[]): number {
            return others.length;
        }
    "##;
    let mut package = compile_overloads_package("@test/direct", source, false);
    let no_gen = submilli_engine::GenericParameters::default;
    let t_gen = || submilli_engine::GenericParameters::unconstrained(vec!["T".into()]);
    let t = || Type::TypeVar("T".into());
    let string = |name: &str| overload_param(name, Type::String, false);
    let number = |name: &str| overload_param(name, Type::Number, false);
    let strings = |name: &str| overload_param(name, Type::Array(Box::new(Type::String)), true);
    let omittable = |name: &str, ty: Type| submilli_engine::Param {
        optional: true,
        ..overload_param(name, ty, false)
    };
    let text = Type::String;
    let mut declare = |name: &str, generics: &dyn Fn() -> _, signatures: Vec<(Vec<_>, Type)>| {
        let mut signatures = signatures
            .into_iter()
            .map(|(params, ret)| (generics(), params, ret));
        let primary = signatures.next().unwrap();
        package.declaration.values.get_mut(name).unwrap().kind =
            overloaded_fn(primary, signatures.collect());
    };
    for name in ["parse", "parseIn"] {
        declare(
            name,
            &no_gen,
            vec![
                (vec![string("text")], Type::Number),
                (vec![string("text"), number("radix")], Type::Number),
            ],
        );
    }
    declare(
        "none",
        &no_gen,
        vec![
            (vec![], text.clone()),
            (
                vec![string("a"), overload_param("b", Type::Boolean, false)],
                text.clone(),
            ),
        ],
    );
    declare(
        "log",
        &no_gen,
        vec![
            (vec![string("text")], Type::Void),
            (vec![string("text"), number("times")], Type::Void),
        ],
    );
    declare(
        "first",
        &no_gen,
        vec![
            (vec![string("text")], text.clone()),
            (vec![string("text"), number("ignored")], text.clone()),
        ],
    );
    declare(
        "rest",
        &no_gen,
        vec![
            (vec![string("a")], text.clone()),
            (vec![string("a"), number("b")], text.clone()),
            (
                vec![
                    string("a"),
                    number("b"),
                    number("c"),
                    omittable("d", Type::Number),
                ],
                text.clone(),
            ),
            (vec![string("a"), strings("items")], text.clone()),
        ],
    );
    for name in ["later", "fixed"] {
        declare(
            name,
            &no_gen,
            vec![
                (vec![string("a")], text.clone()),
                (vec![string("a"), number("b")], text.clone()),
                (vec![string("a"), strings("items")], text.clone()),
            ],
        );
    }
    declare(
        "box",
        &t_gen,
        vec![
            (
                vec![overload_param("value", t(), false)],
                Type::Array(Box::new(t())),
            ),
            (
                vec![overload_param("value", t(), false), number("times")],
                Type::Array(Box::new(t())),
            ),
        ],
    );
    declare(
        "pair",
        &t_gen,
        vec![
            (vec![overload_param("value", t(), false)], text.clone()),
            (
                vec![
                    overload_param("value", t(), false),
                    overload_param("other", t(), false),
                ],
                text.clone(),
            ),
        ],
    );
    declare(
        "gather",
        &t_gen,
        vec![
            (vec![overload_param("value", t(), false)], Type::Number),
            (
                vec![
                    overload_param("value", t(), false),
                    overload_param("a", t(), false),
                    omittable("b", t()),
                ],
                Type::Number,
            ),
        ],
    );

    let consumer = r##"
        import { parse, parseIn, none, log, first, rest, later, fixed, box, pair, gather } from "@test/direct";

        const order: string[] = [];
        function mark(value: string): string { order.push(value); return value; }
        function count(value: number): number { order.push(String(value)); return value; }

        function main(): string {
            log("a");
            log("a", 2);
            const two: [number, number] = [1, 2];
            const ordered = first(mark("x"), count(1)) + rest(mark("y"), count(2), count(3), count(4));
            return [
                parse("7"), parse("11", 2), parseIn("7"), parseIn("11", 2),
                none(), none("a", true),
                ordered, order.join(""),
                rest("a"), rest("a", 1), rest("a", 1, 2), rest("a", 1, 2, undefined), rest("a", ...two), rest("a", "b"), rest("a", "b", "c"),
                later("a"), later("a", 1), later("a", "b"), later("a", "b", "c", "d"),
                fixed("a"), fixed("a", 1), fixed("a", "b"), fixed("a", "b", "c"), fixed("a", "b", "c", "d"),
                box("a").join(""), box(1).length, box("a", 2).join(""),
                pair("a"), pair(1, 2),
                gather(1), gather(1, 2), gather(1, 2, undefined), gather(1, 2, 3),
            ].map((value) => String(value)).join(" ");
        }
    "##;
    let output = run_overloads_consumer(consumer, Some(&package), false, |_| {}, |_| {});
    // Node prints the same.
    assert_eq!(
        output,
        "7 3 7 3 undefined|undefined a|true xy:2,3,4 x1y234 \
         a: a:1 a:1,2 a:1,2, a:1,2 a:b a:b,c \
         a:undefined: a:1: a:b: a:b:c,d \
         a:undefined:undefined a:1:undefined a:b:undefined a:b:c a:b:c \
         a 1 aa string|undefined number|number 0 1 2 2"
    );
}

fn compile_overloads_package(
    name: &str,
    source: &str,
    with_stdlib: bool,
) -> submilli_engine::compile::CompiledPackage {
    let modules = [submilli_engine::compile::PackageSourceModule {
        path: submilli_engine::ModulePath::from("lib"),
        source,
    }];
    let stdlib = if with_stdlib {
        submilli_engine::runtime::stdlib_package_declarations()
    } else {
        submilli_engine::Stdlib::core().package_declarations()
    };
    let stdlib_refs: Vec<_> = stdlib.iter().collect();
    let sources = submilli_engine::compile::package_sources(&modules).unwrap();
    let package_modules = submilli_engine::compile::package_modules(&sources);
    let runtime = submilli_engine::runtime_declarations();
    let config = std::collections::BTreeMap::new();
    submilli_engine::compile::compile_package_request(
        &submilli_engine::EngineFrontEnd,
        &submilli_engine::PackageRequest {
            name,
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib_refs,
            dependencies: &[],
            transitive: &[],
            config: Some(&config),
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .expect("overloads package compiles")
}

fn run_overloads_consumer(
    source: &str,
    package: Option<&submilli_engine::compile::CompiledPackage>,
    with_stdlib: bool,
    configure_store: impl FnOnce(&mut submilli_engine::runtime::StoreData) + Send + 'static,
    rewrite_ast: impl FnOnce(&mut TypedAst) + Send + 'static,
) -> String {
    let source = source.to_owned();
    let package_bundle = package.map(|pkg| {
        (
            pkg.declaration.clone(),
            pkg.wasm.clone(),
            pkg.type_info.clone(),
        )
    });
    std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = if with_stdlib {
                submilli_engine::runtime::stdlib_package_declarations()
            } else {
                submilli_engine::Stdlib::core().package_declarations()
            };
            let stdlib_refs: Vec<_> = stdlib.iter().collect();
            let pkg_dep: Vec<_> = package_bundle.iter().map(|(decl, _, _)| decl).collect();
            let mut request = submilli_engine::script_request(&stdlib_refs);
            request.dependencies = &pkg_dep;
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                source.clone(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;
            rewrite_ast(&mut ast);
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(stdlib.iter())
                .chain(pkg_dep.iter().copied())
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                &source,
                "overloaded-fn-value.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();
            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            configure_store(&mut data);
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let pkg_module = package_bundle
                .as_ref()
                .map(|(_, wasm, _)| wasmtime::Module::new(&engine, wasm).unwrap());
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                if let (Some((decl, _, type_info)), Some(module)) =
                    (&package_bundle, pkg_module.as_ref())
                {
                    submilli_engine::runtime::install_package_modules_async(
                        &mut linker,
                        &mut store,
                        &[submilli_engine::runtime::LinkedPackageModule {
                            module,
                            declaration: decl,
                            type_info,
                        }],
                    )
                    .await
                    .unwrap();
                }
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap()
}

fn codegen_overloads_error(
    source: &str,
    dependency: &submilli_engine::PackageDeclaration,
    rewrite_ast: impl FnOnce(&mut TypedAst) + Send + 'static,
) -> submilli_engine::CompilerFailure {
    codegen_overloads(source, dependency, rewrite_ast).expect_err("expected codegen failure")
}

fn codegen_overloads(
    source: &str,
    dependency: &submilli_engine::PackageDeclaration,
    rewrite_ast: impl FnOnce(&mut TypedAst) + Send + 'static,
) -> Result<submilli_engine::codegen::GeneratedModule, submilli_engine::CompilerFailure> {
    let source = source.to_owned();
    let dependency = dependency.clone();
    std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::Stdlib::core().package_declarations();
            let stdlib_refs: Vec<_> = stdlib.iter().collect();
            let request = submilli_engine::script_request(&stdlib_refs);
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                source.clone(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;
            rewrite_ast(&mut ast);
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(stdlib.iter())
                .chain(std::iter::once(&dependency))
                .collect();
            submilli_engine::codegen::codegen_with_type_info(
                &source,
                "overloaded-fn-value-codegen.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
        })
        .unwrap()
        .join()
        .unwrap()
}

fn install_session_kv(data: &mut submilli_engine::runtime::StoreData) {
    data.session_kv = Some(std::sync::Arc::new(
        submilli_engine::runtime::session_kv::InMemorySessionKv::new(
            submilli_engine::runtime::session_kv::SessionKvLimits::default(),
        ),
    ));
}

fn overload_param(name: &str, ty: Type, rest: bool) -> submilli_engine::Param {
    submilli_engine::Param {
        name: name.into(),
        ty,
        optional: false,
        default: None,
        rest,
    }
}

fn overloaded_fn(
    primary: (
        submilli_engine::GenericParameters,
        Vec<submilli_engine::Param>,
        Type,
    ),
    overloads: Vec<(
        submilli_engine::GenericParameters,
        Vec<submilli_engine::Param>,
        Type,
    )>,
) -> submilli_engine::ValueKind {
    submilli_engine::ValueKind::Function {
        overloads: overloads
            .into_iter()
            .map(|(generics, params, ret)| submilli_engine::MethodOverload {
                generics,
                params,
                ret,
                predicate: None,
            })
            .collect(),
        generics: primary.0,
        params: primary.1,
        ret: primary.2,
        type_predicate: None,
        doc: None,
    }
}

fn fn_ty(
    generics: submilli_engine::GenericParameters,
    params: Vec<Type>,
    optional: usize,
    ret: Type,
    has_rest: bool,
) -> Type {
    Type::Function {
        generics,
        params,
        optional,
        ret: Box::new(ret),
        predicate: None,
        has_rest,
    }
}

fn retype_locals(ast: &mut TypedAst, types: &[(&str, &Type)]) {
    for stmt_id in ast.stmt_ids().unwrap() {
        if let TypedStmtKind::Const { name, ty, .. } | TypedStmtKind::Let { name, ty, .. } =
            &mut ast.try_stmt_mut(stmt_id).unwrap().kind
            && let Some((_, replacement)) = types.iter().find(|(n, _)| *n == name.name.as_str())
        {
            *ty = (*replacement).clone();
        }
    }
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr_mut(id).unwrap();
        if let TypedExprKind::LocalRef { ident, .. } = &expr.kind
            && let Some((_, replacement)) = types.iter().find(|(n, _)| *n == ident.name.as_str())
        {
            expr.ty = (*replacement).clone();
        }
    }
}

fn rewrite_function_ref(
    ast: &mut TypedAst,
    id: submilli_engine::ExprId,
    mangled: submilli_engine::MangledName,
    name: &str,
    ty: Type,
) {
    let expr = ast.try_expr_mut(id).unwrap();
    let span = expr.span;
    expr.kind = TypedExprKind::FunctionRef {
        mangled,
        name: Ident {
            name: name.into(),
            span,
        },
    };
    expr.ty = ty;
}

fn rewrite_unchecked_cast(
    ast: &mut TypedAst,
    id: submilli_engine::ExprId,
    value: submilli_engine::ExprId,
    target_ty: Type,
) {
    let expr = ast.try_expr_mut(id).unwrap();
    expr.kind = TypedExprKind::Cast {
        value,
        target_ty: target_ty.clone(),
        check: None,
    };
    expr.ty = target_ty;
}

fn rewrite_cast_call(
    ast: &mut TypedAst,
    id: submilli_engine::ExprId,
    callee: submilli_engine::ExprId,
    args: Vec<submilli_engine::ExprId>,
    target_ty: Type,
) {
    let span = ast.try_expr(id).unwrap().span;
    let cast = ast
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Cast {
                value: callee,
                target_ty: target_ty.clone(),
                check: None,
            },
            span,
            ty: target_ty,
        })
        .unwrap();
    ast.try_expr_mut(id).unwrap().kind = TypedExprKind::CallClosure {
        callee: cast,
        receiver: None,
        args,
        type_args: vec![],
    };
}

fn rewrite_call_signature(
    ast: &mut TypedAst,
    id: submilli_engine::ExprId,
    receiver: submilli_engine::ExprId,
    args: Vec<submilli_engine::ExprId>,
    type_args: Vec<Type>,
) {
    let span = ast.try_expr(id).unwrap().span;
    let expr = ast.try_expr_mut(id).unwrap();
    if type_args.is_empty() {
        expr.kind = TypedExprKind::MethodCall {
            receiver,
            iface: submilli_engine::mangle::prelude("Object"),
            member: submilli_engine::Member::CallSignature(span),
            args,
            type_predicate: None,
            private_name: None,
        };
    } else {
        expr.kind = TypedExprKind::GenericMethodCall {
            receiver,
            iface: submilli_engine::mangle::prelude("Object"),
            member: submilli_engine::Member::CallSignature(span),
            type_args,
            args: args
                .into_iter()
                .map(|expr| submilli_engine::GenericArgument {
                    expr,
                    is_generic: false,
                })
                .collect(),
            return_cast: None,
            type_predicate: None,
            private_name: None,
        };
    }
}

/// SUB-2639: string export names containing `#` or `%23` (such as
/// `export { f as "C#static#s" }` alongside `export class C { static s() {} }`,
/// or `export { cl as "a#<closure>" }` alongside `export function a() {}`)
/// must stay disjoint from class statics, closure caches, and each other across
/// a package boundary.
#[test]
fn string_export_names_with_hash_do_not_collide_with_statics_or_closure_caches() {
    const PKG: &str = "@t/hash-exports";
    const RENAMES: [(&str, &str); 3] = [
        ("placeholder_static", "C#static#s"),
        ("placeholder_closure", "a#<closure>"),
        ("placeholder_pct", "C%23static%23s"),
    ];

    struct HashExportFrontEnd;

    impl submilli_engine::FrontEnd for HashExportFrontEnd {
        fn parse_script(
            &self,
            source: String,
            file: FileId,
        ) -> Box<dyn submilli_engine::ParsedScript> {
            submilli_engine::EngineFrontEnd.parse_script(source, file)
        }

        fn check_package(
            &self,
            request: &submilli_engine::PackageRequest<'_>,
        ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
            let mut checked = submilli_engine::EngineFrontEnd.check_package(request)?;
            for (placeholder, public_name) in RENAMES {
                let old_mangled = submilli_engine::mangle::package_symbol(PKG, placeholder);
                let new_mangled = submilli_engine::mangle::package_symbol(PKG, public_name);
                for entry in &mut checked.typed_ast.exports {
                    if entry.public_name == old_mangled {
                        entry.public_name = new_mangled.clone();
                    }
                }
                if let Some(mut sym) = checked.declaration.values.remove(placeholder) {
                    sym.name = public_name.to_string();
                    sym.mangled_name = new_mangled;
                    checked
                        .declaration
                        .values
                        .insert(public_name.to_string(), sym);
                }
            }
            Ok(checked)
        }
    }

    let package_source = r#"
        export class C {
            static s(): string {
                return "1";
            }
        }

        export function a(): string {
            return "a";
        }

        export function placeholder_static(): string {
            return "x";
        }

        export function placeholder_closure(): string {
            return "cl";
        }

        export function placeholder_pct(): string {
            return "pct";
        }
    "#;

    let compile_pkg = |front_end: &dyn submilli_engine::FrontEnd| {
        let modules = [submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: package_source,
        }];
        let stdlib = submilli_engine::Stdlib::core().package_declarations();
        let stdlib: Vec<_> = stdlib.iter().collect();
        let sources = submilli_engine::compile::package_sources(&modules).unwrap();
        let package_modules = submilli_engine::compile::package_modules(&sources);
        let runtime = submilli_engine::runtime_declarations();
        let config = std::collections::BTreeMap::new();
        submilli_engine::compile::compile_package_request(
            front_end,
            &submilli_engine::PackageRequest {
                name: PKG,
                root_module: &submilli_engine::ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: submilli_engine::PackageSurface::Public,
            },
        )
        .expect("compile hash-exports package")
    };

    let package = compile_pkg(&HashExportFrontEnd);
    let placeholder_declaration = compile_pkg(&submilli_engine::EngineFrontEnd).declaration;

    let consumer_source = r#"
        import {
            C,
            a,
            placeholder_static as g,
            placeholder_closure as h,
            placeholder_pct as p,
        } from "@t/hash-exports";

        function main(): string {
            const fnA: () => string = a;
            const fnH: () => string = h;
            const distinct = (fnA as unknown) !== (fnH as unknown) && fnA === a && fnH === h;
            return [C.s(), g(), fnA(), h(), fnH(), p(), String(distinct)].join(" ");
        }
    "#;

    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib: Vec<_> = stdlib.iter().collect();
            let dependencies = [&placeholder_declaration];
            let mut request = submilli_engine::script_request(&stdlib);
            request.dependencies = &dependencies;
            let checked = submilli_engine::FrontEnd::parse_script(
                &submilli_engine::EngineFrontEnd,
                consumer_source.to_string(),
                FileId(0),
            )
            .check(&request)
            .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

            let mut ast = checked.typed_ast;
            for id in ast.expr_ids().unwrap() {
                match &mut ast.try_expr_mut(id).unwrap().kind {
                    TypedExprKind::Call { mangled, .. }
                    | TypedExprKind::FunctionRef { mangled, .. } => {
                        for (placeholder, public_name) in RENAMES {
                            if *mangled == submilli_engine::mangle::package_symbol(PKG, placeholder)
                            {
                                *mangled =
                                    submilli_engine::mangle::package_symbol(PKG, public_name);
                            }
                        }
                    }
                    _ => {}
                }
            }

            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let all_deps: Vec<_> = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(std::iter::once(&package.declaration))
                .collect();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                consumer_source,
                "hash-exports.ts",
                FileId(0),
                &ast,
                &all_deps,
            )
            .unwrap();

            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
            data.install_type_info(generated.type_info);
            let mut store = cfg.store_async(&engine, data).unwrap();
            let mut linker = wasmtime::Linker::new(&engine);
            let package_module = wasmtime::Module::new(&engine, &package.wasm).unwrap();
            pollster::block_on(async {
                submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                submilli_engine::runtime::install_package_modules_async(
                    &mut linker,
                    &mut store,
                    &[submilli_engine::runtime::LinkedPackageModule {
                        module: &package_module,
                        declaration: &package.declaration,
                        type_info: &package.type_info,
                    }],
                )
                .await
                .unwrap();
                let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let inst = submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                    .await
                    .unwrap();
                submilli_engine::dispatch_main_async(&mut store, &inst)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();

    assert_eq!(output, "1 x a cl cl pct true");
}

/// SUB-2639: dynamic member dispatch must escape `#`/`%` in member names and
/// must not expose compiler-only `#`-prefixed `ObjectConstructor` helpers.
#[test]
fn dynamic_member_dispatch_cannot_forge_vtable_or_internal_prelude_helpers() {
    let source = r##"
        interface Forged {
            "foo#toString"(): string;
            "%23toJson"(value: unknown): string;
            "#toJson"(value: unknown): string;
        }

        function forge(_v: unknown): Forged {
            return {
                "foo#toString": (): string => "dummy",
                "%23toJson": (_value: unknown): string => "dummy",
                "#toJson": (_value: unknown): string => "dummy",
            };
        }

        function probe(name: string, run: () => string): string {
            try {
                return "ok:" + run();
            } catch (error) {
                return error instanceof TypeError ? name + ":TypeError" : name + ":other";
            }
        }

        function main(): string {
            const forgedObj = forge({});
            const forgedCtor = forge(Object);
            return [
                probe("vtable", () => forgedObj["foo#toString"]()),
                probe("pct", () => forgedCtor["%23toJson"]({ a: 1 })),
                probe("hash", () => forgedCtor["#toJson"]({ a: 1 })),
            ].join("|");
        }
    "##;

    let output = run(source, |ast| {
        let forge_mangled = submilli_engine::mangle::package_symbol("main", "forge");
        let mut rewritten = 0usize;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr(id).unwrap();
            let target_ty = expr.ty.clone();
            if let TypedExprKind::Call { mangled, args, .. } = &expr.kind
                && *mangled == forge_mangled
            {
                let value = args[0];
                rewrite_unchecked_cast(ast, id, value, target_ty);
                rewritten += 1;
            }
        }
        assert_eq!(rewritten, 2);
    });
    assert_eq!(output, "vtable:TypeError|pct:TypeError|hash:TypeError");
}

#[test]
fn field_read_off_bare_alias_reference_host_call_loads_and_runs() {
    // SUB-2634: a host function's result typed by a bare `Type::AliasRef`
    // (such as `submilli:human#Answer`, an alias of `ChoiceAnswer | TextAnswer`)
    // lowers to `(ref null $Object)`. Field reads, optional chains, writes,
    // postfix updates, and interface properties directly off that call must
    // cast/dispatch cleanly without Wasm validation errors.
    let source = r#"
import { ask } from "submilli:human";
import { URL, parse } from "submilli:url";

interface ChoiceLike { kind: "choice"; answer: string; answeredBy: string }
interface TextLike { kind: "text"; answer: string; answeredBy: string }
type LocalAnswer = ChoiceLike | TextLike;
type BoxAlias = { n: number };
type TextAlias = string;
interface Greeter {
    greet(name: string): string;
}
type BytesAlias = Uint8Array;
type PairAlias = [number, string];
type GreeterAlias = Greeter;
type UrlAlias = URL;
type MatchAlias = RegExpExecArray;

function makeAnswer(a: string): LocalAnswer {
    return { kind: "text", answer: a, answeredBy: "bob" };
}
function makeMaybeAnswer(a: string): LocalAnswer | null {
    return makeAnswer(a);
}
function makeBox(n: number): BoxAlias {
    return { n };
}
function makeText(): TextAlias {
    return "  hi  ";
}
function makeMaybeText(): TextAlias | null {
    return makeText();
}
function makeBytes(): BytesAlias {
    return new Uint8Array(3);
}
function makePair(): PairAlias {
    return [7, "pair"];
}
function makeGreeter(): GreeterAlias {
    return { greet: (name: string) => `hi ${name}` };
}
function makeMaybeGreeter(): GreeterAlias | null {
    return makeGreeter();
}
function makeUrl(): UrlAlias {
    return parse("https://example.com/path");
}
function makeMaybeUrl(): UrlAlias | null {
    return makeUrl();
}
function makeMatch(): MatchAlias {
    return /b/.exec("abc")!;
}

function main(): string {
    let askResult = "";
    try {
        askResult = ask({ text: "q?", answer: "text" }).answer;
    } catch (e) {
        askResult = "c";
    }
    let askBy = "";
    try {
        askBy = ask({ text: "q?", answer: "text" }).answeredBy;
    } catch (e) {
        askBy = "b";
    }
    const localAns = makeAnswer("ok").answer;
    const localOpt = makeMaybeAnswer("opt")?.answer ?? "bad";
    const box = makeBox(10);
    box.n = 20;
    const prev = box.n++;
    const textLen = makeText().length;
    const optTextLen = makeMaybeText()?.length ?? -1;
    const optTrim = makeMaybeText()?.trim() ?? "";
    const bytesLen = makeBytes().length;
    const pairLen = makePair().length;
    const pairSliceLen = makePair().slice(0).length;
    const greetVal = makeGreeter().greet("a");
    const optGreetVal = makeMaybeGreeter()?.greet("b") ?? "";
    const host = makeUrl().host;
    const optHost = makeMaybeUrl()?.host ?? "";
    const matchSliceLen = makeMatch().slice(0).length;
    const matchIdx = makeMatch().index;
    return `${askResult}|${askBy}|${localAns}|${localOpt}|${prev}|${box.n}|${textLen}|${optTextLen}|${optTrim}|${bytesLen}|${pairLen}|${pairSliceLen}|${greetVal}|${optGreetVal}|${host}|${optHost}|${matchSliceLen}|${matchIdx}`;
}
"#;
    let stdlib = submilli_engine::runtime::stdlib_package_declarations();
    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (mut ast, diagnostics) =
                submilli_engine::compile::typecheck_to_typed_ast(source, FileId(0));
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let answer_ref = Type::AliasRef {
                package: submilli_engine::Package("submilli:human".into()),
                name: "Answer".into(),
                mangled: submilli_engine::mangle::package_symbol("submilli:human", "Answer"),
                args: Vec::new(),
            };
            let local_answer_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "LocalAnswer".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "LocalAnswer"),
                args: Vec::new(),
            };
            let box_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "BoxAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "BoxAlias"),
                args: Vec::new(),
            };
            let text_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "TextAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "TextAlias"),
                args: Vec::new(),
            };
            let bytes_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "BytesAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "BytesAlias"),
                args: Vec::new(),
            };
            let pair_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "PairAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "PairAlias"),
                args: Vec::new(),
            };
            let greeter_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "GreeterAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "GreeterAlias"),
                args: Vec::new(),
            };
            let url_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "UrlAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "UrlAlias"),
                args: Vec::new(),
            };
            let match_ref = Type::AliasRef {
                package: submilli_engine::Package("main".into()),
                name: "MatchAlias".into(),
                mangled: submilli_engine::mangle::package_symbol("main", "MatchAlias"),
                args: Vec::new(),
            };
            let mut rewritten = 0usize;
            let ids: Vec<_> = ast.expr_ids().unwrap().collect();
            for id in ids {
                let expr = ast.try_expr_mut(id).unwrap();
                match &expr.kind {
                    TypedExprKind::Call { mangled, .. } => {
                        let bare = match mangled.as_str() {
                            "submilli:human#ask" => answer_ref.clone(),
                            "main#makeAnswer" => local_answer_ref.clone(),
                            "main#makeMaybeAnswer" => {
                                Type::Union(vec![local_answer_ref.clone(), Type::Null])
                            }
                            "main#makeBox" => box_ref.clone(),
                            "main#makeText" => text_ref.clone(),
                            "main#makeMaybeText" => Type::Union(vec![text_ref.clone(), Type::Null]),
                            "main#makeBytes" => bytes_ref.clone(),
                            "main#makePair" => pair_ref.clone(),
                            "main#makeGreeter" => greeter_ref.clone(),
                            "main#makeMaybeGreeter" => {
                                Type::Union(vec![greeter_ref.clone(), Type::Null])
                            }
                            "main#makeUrl" => url_ref.clone(),
                            "main#makeMaybeUrl" => Type::Union(vec![url_ref.clone(), Type::Null]),
                            "main#makeMatch" => match_ref.clone(),
                            _ => continue,
                        };
                        expr.ty = bare;
                        rewritten += 1;
                    }
                    TypedExprKind::LocalRef { ident, .. } if ident.name == "box" => {
                        expr.ty = box_ref.clone();
                        rewritten += 1;
                    }
                    _ => {}
                }
            }
            let stmt_ids: Vec<_> = ast.stmt_ids().unwrap().collect();
            for id in stmt_ids {
                if let TypedStmtKind::Const { name, ty, .. } =
                    &mut ast.try_stmt_mut(id).unwrap().kind
                    && name.name == "box"
                {
                    *ty = box_ref.clone();
                }
            }
            assert!(
                rewritten >= 8,
                "expected expressions to rewrite, got {rewritten}"
            );
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let dependencies = prelude
                .iter()
                .chain(host)
                .chain(internal)
                .chain(stdlib.iter())
                .collect::<Vec<_>>();
            let generated = submilli_engine::codegen::codegen_with_type_info(
                source,
                "typed-values.ts",
                FileId(0),
                &ast,
                &dependencies,
            )
            .unwrap();
            let compiled = submilli_engine::CompiledScript {
                wasm: generated.wasm,
                type_info: generated.type_info,
                warnings: vec![],
                timings: Default::default(),
            };
            pollster::block_on(RuntimeConfig::default().run_compiled(&compiled))
                .expect("valid typed program loads and runs")
                .value
                .expect("main returns a value")
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(
        output,
        "c|b|ok|opt|20|21|6|6|hi|3|2|2|hi a|hi b|example.com|example.com|1|1"
    );
}

/// Every alias the source's types name, as a front end that keeps only the
/// reference writes them.
#[test]
fn an_operation_reads_what_a_bare_alias_reference_refers_to() {
    let source = include_str!("typed_value_sources/alias-receivers.ts");
    let value = run(source, |ast| {
        let referred = refer_to_aliases(ast);
        assert!(referred > 60, "{referred} types referred to an alias");
    });
    assert_eq!(
        value,
        "1,1,2,20,3,y,7,seven,250,e,c,6,5,b,none\
         |1,2,no,20,no,255,no,y,no,3,no\
         |6,3,6,1/21/30,20,1,0,255\
         |3,101,ab"
    );
}

/// The arguments of an alias are references too, so an alias can be applied to
/// itself without a cycle.
#[test]
fn an_operation_reads_through_an_alias_applied_to_itself() {
    let source = r#"
        type Nullable<T> = T | null;
        type Add = (a: number, b: number) => number;
        function add(): Nullable<Nullable<Add>> { return (a, b) => a + b; }
        function bytes(): Nullable<Nullable<Uint8Array>> { return new Uint8Array([1, 2]); }
        function text(): Nullable<Nullable<string>> { return "hey"; }
        function main(): string {
            return [String(add()?.(1, 2)), String(bytes()?.[1]), String(text()?.[1])].join();
        }
    "#;
    let value = run(source, |ast| {
        assert!(refer_to_aliases(ast) > 0);
    });
    assert_eq!(value, "3,2,e");
}

/// `for…in` tests its object for `null` and `undefined`, and a `typeof` test
/// narrows its value: both give a value typed by the reference another type.
#[test]
fn a_guard_narrows_a_value_typed_by_a_bare_alias_reference() {
    let source = include_str!("typed_value_sources/alias-narrowing.ts");
    let value = run(source, |ast| {
        let referred = refer_to_aliases(ast);
        assert!(referred > 60, "{referred} types referred to an alias");
    });
    assert_eq!(
        value,
        "a1b2|abxy01c|s4|n8|od|AB|o1|f2|none|v3|null|14|TEXT\
         |f1,AB,5,7,7,yes,5,2,1,9,n,0,1"
    );
}

/// An interface can extend a class, an array, or an alias of either. The
/// engine's own typechecker takes none of them as a base.
#[test]
fn an_interface_extends_a_class_or_an_alias_of_one() {
    let source = r#"
        interface Base { readonly size: number; get(key: string): number | undefined }
        interface Extended extends Base { extra?: number }
        interface Again extends Extended { more?: number }

        function read(map: Extended): number {
            return map.size + (map.extra ?? 0) + (map.get("a") ?? 0) - 1;
        }
        function readAgain(map: Again): number {
            return read(map) + (map.more ?? 0);
        }

        function main(): string {
            const map = new Map<string, number>();
            map.set("a", 2);
            return [read(map), readAgain(map)].join();
        }
    "#;
    let map = Type::ClassRef {
        package: submilli_engine::Package("submilli:prelude".into()),
        name: "Map".into(),
        mangled: submilli_engine::mangle::prelude("Map"),
        args: vec![Type::String, Type::Number],
    };
    let readonly = Type::Readonly(Box::new(map.clone()));
    let reference = Type::AliasRef {
        package: submilli_engine::Package("submilli:prelude".into()),
        name: "ReadonlyMap".into(),
        mangled: submilli_engine::mangle::prelude("ReadonlyMap"),
        args: vec![Type::String, Type::Number],
    };
    let alias = Type::alias_ty(
        submilli_engine::Package("submilli:prelude".into()),
        "ReadonlyMap",
        submilli_engine::mangle::prelude("ReadonlyMap"),
        vec![Type::String, Type::Number],
        Box::new(readonly.clone()),
    );
    let array = Type::Array(Box::new(Type::Number));
    for base in [map, readonly, alias, reference, array] {
        let shown = format!("{base:?}");
        let value = run(source, |ast| {
            let extended = ast.types.iter_mut().find_map(|decl| match decl {
                submilli_engine::TypedTypeDecl::Interface(iface)
                    if iface.name.name == "Extended" =>
                {
                    Some(iface)
                }
                _ => None,
            });
            extended.unwrap().extends = vec![base];
        });
        assert_eq!(value, "2,2", "{shown}");
    }
}

/// A package's tree holds the aliases of all its modules. Another module's
/// alias of the same name must not type this one's value.
#[test]
fn an_operation_ignores_another_modules_alias_of_the_same_name() {
    let source = "
        type Row = number[];
        function row(): Row { return [7]; }
        function main(): number { return row()[0]!; }
    ";
    let value = run(source, |ast| {
        let mut other = ast.types[0].clone();
        let submilli_engine::TypedTypeDecl::Alias(alias) = &mut other else {
            panic!("`Row` is an alias");
        };
        alias.name.span.file = FileId(1);
        alias.ty = Type::String;
        ast.types.push(other);
        assert!(refer_to_aliases(ast) > 0);
    });
    assert_eq!(value, "7");
}

/// Two modules' aliases of one name, which the typed declarations don't tell
/// apart: neither body is used for the other's value. The package compiles, but
/// the element reads fail when they run, as SUB-2836 describes.
#[test]
fn a_package_whose_modules_name_different_aliases_alike_compiles() {
    let package = compile_alias_references(&[
        (
            "lib",
            r#"
                import { other, read } from "./other";
                type Row = number[];
                function rows(): Row { return [1]; }
                export function own(): number { return rows()[0]!; }
                export function across(): number { return other(); }
                export function reading(): number { return read(); }
            "#,
        ),
        (
            "other",
            r#"
                type Row = { [key: string]: number };
                function row(): Row { return { a: 7 }; }
                export function other(): number { return Object.keys(row()).length; }
                export function read(): number { return row()["a"]!; }
            "#,
        ),
    ]);
    // An unknown body may hold a getter, so the element reads are reported.
    assert_eq!(
        effect_counts(&package),
        std::collections::BTreeMap::from([("own", 1), ("across", 0), ("reading", 1)])
    );
}

/// A front end that types values with bare alias references.
struct AliasReferencesFrontEnd;

impl submilli_engine::FrontEnd for AliasReferencesFrontEnd {
    fn parse_script(&self, source: String, file: FileId) -> Box<dyn submilli_engine::ParsedScript> {
        submilli_engine::EngineFrontEnd.parse_script(source, file)
    }

    fn check_package(
        &self,
        request: &submilli_engine::PackageRequest<'_>,
    ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
        let mut checked = submilli_engine::EngineFrontEnd.check_package(request)?;
        assert!(refer_to_aliases(&mut checked.typed_ast) > 0);
        Ok(checked)
    }
}

/// The authority map reads a receiver's alias as what it refers to: a read of a
/// record may run a getter, and a read of an array may not.
#[test]
fn authority_reads_what_a_bare_alias_reference_refers_to() {
    let package = compile_alias_references(&[(
        "lib",
        r#"
            export type Fields = { [key: string]: unknown };
            export type Names = string[];
            export function read(r: Fields): unknown { return r["x"]; }
            export function readOptional(r: Fields | undefined): unknown { return r?.["x"]; }
            export function write(r: Fields): void { r["x"] = 1; }
            export function readArray(a: Names): string { return a[0]!; }
            export function readArrayLength(a: Names | null): number { return a?.length ?? 0; }
        "#,
    )]);
    assert_eq!(
        effect_counts(&package),
        std::collections::BTreeMap::from([
            ("read", 1),
            ("readArray", 0),
            ("readArrayLength", 0),
            ("readOptional", 1),
            ("write", 1),
        ])
    );
}

fn compile_alias_references(modules: &[(&str, &str)]) -> submilli_engine::CompiledPackage {
    let modules: Vec<_> = modules
        .iter()
        .map(
            |(path, source)| submilli_engine::compile::PackageSourceModule {
                path: submilli_engine::ModulePath::from(*path),
                source,
            },
        )
        .collect();
    let stdlib = submilli_engine::Stdlib::core().package_declarations();
    let stdlib: Vec<_> = stdlib.iter().collect();
    let sources = submilli_engine::compile::package_sources(&modules).unwrap();
    let runtime = submilli_engine::runtime_declarations();
    submilli_engine::compile::compile_package_request(
        &AliasReferencesFrontEnd,
        &submilli_engine::PackageRequest {
            name: "@test/aliases",
            root_module: &submilli_engine::ModulePath::from("lib"),
            modules: &submilli_engine::compile::package_modules(&sources),
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib,
            dependencies: &[],
            transitive: &[],
            config: None,
            surface: submilli_engine::PackageSurface::Public,
        },
    )
    .unwrap()
}

/// How many effects each exported function of `package` may have.
fn effect_counts(
    package: &submilli_engine::CompiledPackage,
) -> std::collections::BTreeMap<&str, usize> {
    package
        .authority_map
        .routes
        .iter()
        .map(|route| {
            let (_, name) = route.callable.rsplit_once('#').unwrap();
            (name, route.effects.len())
        })
        .collect()
}

/// Replaces each alias written with its body by a bare reference to it in the
/// types of values, bindings and signatures, and returns how many there were.
fn refer_to_aliases(ast: &mut TypedAst) -> usize {
    let mut referred = 0;
    let mut refer = |ty: &mut Type| {
        if let Some(reference) = bare_alias_reference(ty) {
            *ty = reference;
            referred += 1;
        }
    };
    for function in &mut ast.functions {
        refer(&mut function.return_type);
        for param in &mut function.params {
            refer(&mut param.ty);
        }
    }
    for id in ast.expr_ids().unwrap().collect::<Vec<_>>() {
        let expr = ast.try_expr_mut(id).unwrap();
        refer(&mut expr.ty);
        if let TypedExprKind::OptionalChain { parts, .. } = &mut expr.kind {
            for part in parts {
                let mut ty = part.result_ty().clone();
                refer(&mut ty);
                part.set_result_ty(ty);
            }
        }
    }
    for id in ast.stmt_ids().unwrap().collect::<Vec<_>>() {
        if let TypedStmtKind::Const { ty, .. }
        | TypedStmtKind::Let { ty, .. }
        | TypedStmtKind::AssignLocal { target_ty: ty, .. } =
            &mut ast.try_stmt_mut(id).unwrap().kind
        {
            refer(ty);
        }
    }
    referred
}

fn bare_alias_reference(ty: &Type) -> Option<Type> {
    match ty {
        Type::Alias {
            mangled,
            package,
            name,
            args,
            ..
        } => Some(Type::AliasRef {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: args.clone(),
        }),
        Type::Union(members) if members.iter().any(|m| bare_alias_reference(m).is_some()) => {
            Some(Type::union(
                members
                    .iter()
                    .map(|member| bare_alias_reference(member).unwrap_or_else(|| member.clone()))
                    .collect(),
            ))
        }
        _ => None,
    }
}

#[test]
fn checked_cast_of_regex_match_to_interface_without_groups_loads_and_runs() {
    // SUB-2466: an interface narrowing test carrying `RegExpMatch` without a
    // `groups` member (and with no index signature anywhere in the program)
    // must validate the match's own fields and import record helpers.
    let source = r#"
interface Hit { index: number; input: string }
interface HasIndex { index: number; length: number }

function main(): string {
    const u: unknown = /b/.exec("abc");
    const h = u as Hit;
    const hi = u as HasIndex;
    return `${h.index + h.input.length}|${hi.index + hi.length}`;
}
"#;
    let output = run(source, |ast| {
        let mut saw_regexp_match = 0usize;
        for test in ast.runtime_type_tests.values_mut() {
            if let submilli_engine::FieldNarrowingTest::Interface(iface) = test
                && !iface.members.contains_key("groups")
                && iface.members.contains_key("index")
            {
                assert!(
                    iface
                        .non_shape_carriers
                        .contains(&submilli_engine::InterfaceCarrier::RegExpMatch),
                    "expected RegExpMatch carrier for interface with index; members={:?}, carriers={:?}",
                    iface.members.keys().collect::<Vec<_>>(),
                    iface.non_shape_carriers,
                );
                saw_regexp_match += 1;
            }
        }
        assert!(
            saw_regexp_match >= 2,
            "expected Hit and HasIndex to carry RegExpMatch"
        );
    });
    assert_eq!(output, "4|2");
}

/// SUB-2675 / CD-041: a package's `PackageDeclaration` may hold another
/// package's re-exported class, function, or variable under that declaring
/// package's mangled name (`@t/base#C`, `mod:@t/base#internal#Inner`,
/// `@t/base#double`, `@t/base#counter`) with no `ExportEntry` of its own.
/// Codegen imports each symbol from its declaring package, deduplicates across
/// re-exporting declarations in any dependency order, and shares one function,
/// one closure cache, one live global, and one nominal class identity.
#[test]
fn reexported_package_class_function_and_variable_keep_declaring_package_identity() {
    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(|| {
            use submilli_engine::FrontEnd;
            use submilli_engine::compile::{
                PackageSourceModule, compile_package_checked, compile_package_with_transitive,
            };

            let base_modules = [
                PackageSourceModule {
                    path: submilli_engine::ModulePath::from("internal"),
                    source: r#"
                        export class Inner {
                            static tag: string = "base";
                            get(): number { return 5; }
                        }
                    "#,
                },
                PackageSourceModule {
                    path: submilli_engine::ModulePath::from("lib"),
                    source: r#"
                        export { Inner } from "./internal";
                        export class C {
                            static n: number = 1;
                            static plusTen(): number { return C.n + 10; }
                            static id<T>(x: T): T { return x; }
                            get(): number { return 2; }
                        }
                        export class StaticOnly {
                            static factor: number = 3;
                            static scale(n: number): number { return n * StaticOnly.factor; }
                        }
                        export function double(n: number): number { return n * 2; }
                        export function id<T>(x: T): T { return x; }
                        export let counter: number = 0;
                        export function bump(): void { counter = counter + 1; }
                        export function getBaseDouble(): (n: number) => number { return double; }
                    "#,
                },
            ];
            let base = compile_package_checked(
                "@t/base",
                submilli_engine::ModulePath::from("lib"),
                &base_modules,
                &[],
            )
            .unwrap();

            // `@t/mid` uses `double` and `C` internally and re-exports `@t/base`'s
            // symbols solely via `PackageDeclaration` (no `ExportEntry` for them).
            let mid_modules = [PackageSourceModule {
                path: submilli_engine::ModulePath::from("lib"),
                source: r#"
                    import { C, double } from "@t/base";
                    export function quad(n: number): number { return double(double(n)); }
                    export function getMidDouble(): (n: number) => number { return double; }
                    export function makeC(): C { return new C(); }
                "#,
            }];
            let mut mid = compile_package_checked(
                "@t/mid",
                submilli_engine::ModulePath::from("lib"),
                &mid_modules,
                &[&base.declaration],
            )
            .unwrap();
            for name in ["double", "id", "counter", "bump"] {
                mid.declaration
                    .values
                    .insert(name.to_string(), base.declaration.values[name].clone());
            }
            // Also re-export a host function (`submilli:number#parseInt`, which
            // carries a host parameter default for `radix`) under `@t/mid` so
            // codegen must still route it to `submilli:number` with host defaults.
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let number_decl = host
                .iter()
                .find(|d| d.package_name == "submilli:number")
                .unwrap();
            let mut mid_parse_int = number_decl.values["parseInt"].clone();
            mid_parse_int.name = "midParseInt".to_string();
            mid.declaration
                .values
                .insert("midParseInt".to_string(), mid_parse_int);
            // Also re-export the same function under an alias to verify deduplication.
            let mut mid_double = base.declaration.values["double"].clone();
            mid_double.name = "midDouble".to_string();
            mid.declaration
                .values
                .insert("midDouble".to_string(), mid_double);
            for name in ["C", "Inner", "StaticOnly"] {
                mid.declaration
                    .types
                    .insert(name.to_string(), base.declaration.types[name].clone());
            }
            let mut mid_c = base.declaration.types["C"].clone();
            mid_c.name = "MidC".to_string();
            mid.declaration.types.insert("MidC".to_string(), mid_c);
            let mut mid_type_c = base.declaration.types["C"].clone();
            mid_type_c.name = "MidTypeC".to_string();
            mid_type_c.type_only = true;
            mid.declaration
                .types
                .insert("MidTypeC".to_string(), mid_type_c);

            // 3-hop re-exporting package `@t/top` holding `@t/base`'s symbols through `@t/mid`.
            let top_modules = [PackageSourceModule {
                path: submilli_engine::ModulePath::from("lib"),
                source: r#"
                    export function topOwn(): number { return 9; }
                "#,
            }];
            let mut top = compile_package_with_transitive(
                "@t/top",
                submilli_engine::ModulePath::from("lib"),
                &top_modules,
                &[&mid.declaration],
                &[&base.declaration],
            )
            .unwrap();
            for name in ["double", "counter", "bump"] {
                top.declaration
                    .values
                    .insert(name.to_string(), base.declaration.values[name].clone());
            }
            top.declaration
                .types
                .insert("C".to_string(), base.declaration.types["C"].clone());

            // `EngineFrontEnd` builds the exact `TypedAst` that `ts-rust` emits
            // for imports through `@t/mid` and `@t/top`: every reference to
            // `@t/base`'s symbols carries `@t/base`'s mangled names. We then
            // pass `mid.declaration` and `top.declaration` (holding `@t/base`'s
            // symbols under `@t/base`'s mangled names) alongside `base.declaration`
            // to codegen in every order.
            let consumer_source = r#"
                import {
                    C,
                    MidC,
                    Inner,
                    StaticOnly,
                    double,
                    midDouble,
                    id,
                    midParseInt,
                    counter,
                    bump,
                    quad,
                    getMidDouble,
                    makeC,
                } from "@t/mid";
                import { double as dTop, C as CTop, topOwn } from "@t/top";
                import {
                    C as CBase,
                    double as dBase,
                    getBaseDouble,
                } from "@t/base";

                class Sub extends C {
                    get(): number { return super.get() + 10; }
                }

                function applyId(f: (x: string) => string): string {
                    return f("gen");
                }

                function main(): string {
                    bump();
                    const sub = new Sub();
                    const inner = new Inner();
                    return [
                        `${double(4)}`,
                        `${midDouble(4)}`,
                        `${dTop(4)}`,
                        `${quad(1)}`,
                        `${counter}`,
                        `${double === dBase}`,
                        `${double === midDouble}`,
                        `${double === dTop}`,
                        `${getMidDouble() === getBaseDouble()}`,
                        `${new C() instanceof CBase}`,
                        `${new MidC() instanceof CTop}`,
                        `${makeC() instanceof CBase}`,
                        `${C.n}`,
                        `${C.plusTen()}`,
                        `${C.id("ok")}`,
                        `${new C().get()}`,
                        `${sub.get()}`,
                        `${sub instanceof CBase}`,
                        `${Inner.tag}`,
                        `${inner.get()}`,
                        `${topOwn()}`,
                        `${id<string>("top")}`,
                        `${applyId(id)}`,
                        `${StaticOnly.scale(4)}`,
                        `${midParseInt("42")}`,
                    ].join(" ");
                }
            "#;

            let prelude_refs: Vec<_> = prelude.iter().collect();
            let host_refs: Vec<_> = host.iter().collect();
            let direct_deps = [&base.declaration, &mid.declaration, &top.declaration];
            let parsed =
                submilli_engine::EngineFrontEnd.parse_script(consumer_source.to_owned(), FileId(0));
            let request = submilli_engine::ScriptRequest {
                dependencies: &direct_deps,
                ..submilli_engine::ScriptRequest::new(&prelude_refs, &host_refs)
            };
            let checked = parsed.check(&request).unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let ast = submilli_engine::desugar(
                submilli_engine::capture(checked.typed_ast).unwrap(),
                FileId(0),
            )
            .unwrap();

            // Verify every dependency order (including `@t/mid` placed before
            // `host` so `submilli:number#parseInt` sees `@t/mid` first) produces
            // identical, single-owner imports and runs.
            let orders: Vec<Vec<&submilli_engine::PackageDeclaration>> = vec![
                prelude
                    .iter()
                    .chain(host)
                    .chain(internal)
                    .chain([&base.declaration, &mid.declaration, &top.declaration])
                    .collect(),
                prelude
                    .iter()
                    .chain(host)
                    .chain(internal)
                    .chain([&top.declaration, &mid.declaration, &base.declaration])
                    .collect(),
                std::iter::once(&mid.declaration)
                    .chain(prelude)
                    .chain(host)
                    .chain(internal)
                    .chain([&base.declaration, &top.declaration])
                    .collect(),
            ];
            let mut results = Vec::new();
            for all_deps in orders {
                let generated = submilli_engine::codegen::codegen_with_type_info(
                    consumer_source,
                    "reexport-consumer.ts",
                    FileId(0),
                    &ast,
                    &all_deps,
                )
                .unwrap();

                let cfg = RuntimeConfig::default();
                let engine = cfg.engine().unwrap();
                let base_module = wasmtime::Module::new(&engine, &base.wasm).unwrap();
                let mid_module = wasmtime::Module::new(&engine, &mid.wasm).unwrap();
                let top_module = wasmtime::Module::new(&engine, &top.wasm).unwrap();
                let consumer_module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();

                // Every `@t/base` symbol must be imported exclusively from `@t/base`,
                // and re-exported `submilli:number#parseInt` from `submilli:number`.
                let mut seen_imports = std::collections::BTreeSet::new();
                for import in consumer_module.imports() {
                    let key = (import.module().to_string(), import.name().to_string());
                    assert!(
                        seen_imports.insert(key.clone()),
                        "duplicate Wasm import: {key:?}"
                    );
                    if import.name().starts_with("@t/base#")
                        || import.name().starts_with("mod:@t/base#")
                    {
                        assert_eq!(
                            import.module(),
                            "@t/base",
                            "re-exported base symbol `{}` imported from `{}` instead of `@t/base`",
                            import.name(),
                            import.module()
                        );
                    }
                    if import.name() == "submilli:number#parseInt" {
                        assert_eq!(import.module(), "submilli:number");
                    }
                }

                let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
                data.install_type_info(generated.type_info);
                let mut store = cfg.store_async(&engine, data).unwrap();
                let mut linker = wasmtime::Linker::new(&engine);
                let run_out = pollster::block_on(async {
                    submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                        .await
                        .unwrap();
                    submilli_engine::runtime::install_package_modules_async(
                        &mut linker,
                        &mut store,
                        &[
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &base_module,
                                declaration: &base.declaration,
                                type_info: &base.type_info,
                            },
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &mid_module,
                                declaration: &mid.declaration,
                                type_info: &mid.type_info,
                            },
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &top_module,
                                declaration: &top.declaration,
                                type_info: &top.type_info,
                            },
                        ],
                    )
                    .await
                    .unwrap();
                    let inst = submilli_engine::instantiate_program_async(
                        &linker,
                        &mut store,
                        &consumer_module,
                    )
                    .await
                    .unwrap();
                    submilli_engine::dispatch_main_async(&mut store, &inst)
                        .await
                        .unwrap()
                        .unwrap()
                });
                results.push(run_out);
            }
            results
        })
        .unwrap()
        .join()
        .unwrap();

    for result in &output {
        assert_eq!(
            result,
            "8 8 8 4 1 true true true true true true true 1 11 ok 2 12 true base 5 9 top gen 12 42"
        );
    }
}

/// SUB-2675 / CD-041: when `@t/base` lowers a function, global, or class
/// constructor via `runtime_functions`/`runtime_globals` and `@t/mid`
/// re-exports it without copying `@t/base`'s runtime tables, codegen must
/// consult `@t/base`'s declaration even when `@t/mid` precedes `@t/base` in
/// `dependencies` (as happens when `@t/base` is a transitive dependency).
#[test]
fn reexported_runtime_widened_symbols_use_declaring_package_runtime_signatures() {
    let results = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(|| {
            use submilli_engine::FrontEnd;
            use submilli_engine::compile::{PackageSourceModule, compile_package_checked};

            // A function whose runtime ABI differs from its authored signature
            // (a runtime_values-widened return type + an overloaded declaration
            // whose compiled implementation has a distinct runtime signature),
            // a mutable global, and a class read as a constructor value.
            let base_modules = [PackageSourceModule {
                path: submilli_engine::ModulePath::from("lib"),
                source: r#"
                    export function fmt(x: number | string, y?: number): string {
                        if (typeof x === "number") {
                            return `n:${x}`;
                        }
                        return `s:${x}:${y ?? 0}`;
                    }

                    export function widened(flag: boolean): number {
                        const obj: { v: number | string } = { v: 7 };
                        const alias = obj;
                        if (typeof obj.v === "number") {
                            if (flag) {
                                alias.v = "changed";
                            }
                            return obj.v;
                        }
                        return 0;
                    }

                    export let slot: string | number = 1;
                    export function flip(): void {
                        slot = "two";
                    }

                    export class Box {
                        readonly value: number;
                        constructor(v: number) {
                            this.value = v;
                        }
                    }
                "#,
            }];
            let mut base = compile_package_checked(
                "@t/base",
                submilli_engine::ModulePath::from("lib"),
                &base_modules,
                &[],
            )
            .unwrap();
            let fmt_mangled = submilli_engine::mangle::package_symbol("@t/base", "fmt");
            let widened_mangled = submilli_engine::mangle::package_symbol("@t/base", "widened");
            assert!(
                base.declaration
                    .runtime_functions
                    .contains_key(&fmt_mangled),
                "base declaration must record runtime_functions for fmt"
            );
            assert_eq!(
                base.declaration
                    .runtime_functions
                    .get(&widened_mangled)
                    .map(|sig| &sig.ret),
                Some(&Type::Unknown),
                "base declaration must record runtime-widened return for widened()"
            );

            // Give `fmt` an overloaded authored view whose merged ABI differs
            // from its compiled implementation (`runtime_functions`), matching
            // what `ts-rust` emits for overloaded functions.
            if let submilli_engine::ValueKind::Function {
                overloads,
                params,
                ret,
                ..
            } = &mut base.declaration.values.get_mut("fmt").unwrap().kind
            {
                *params = vec![submilli_engine::Param::new("x", Type::Number)];
                *overloads = vec![submilli_engine::MethodOverload {
                    generics: Default::default(),
                    params: vec![
                        submilli_engine::Param::new("x", Type::String),
                        submilli_engine::Param::new("y", Type::Number),
                    ],
                    ret: Type::String,
                    predicate: None,
                }];
                *ret = Type::String;
            }

            let mid_modules = [PackageSourceModule {
                path: submilli_engine::ModulePath::from("lib"),
                source: r#"export const midTag: string = "mid";"#,
            }];
            let mut mid = compile_package_checked(
                "@t/mid",
                submilli_engine::ModulePath::from("lib"),
                &mid_modules,
                &[&base.declaration],
            )
            .unwrap();
            // Copy ONLY the public symbols (not runtime_functions/runtime_globals/
            // runtime_types/closure_caches), matching CD-041.
            for name in ["fmt", "widened", "slot", "flip"] {
                mid.declaration
                    .values
                    .insert(name.to_string(), base.declaration.values[name].clone());
            }
            mid.declaration
                .types
                .insert("Box".to_string(), base.declaration.types["Box"].clone());

            let consumer_source = r#"
                import { fmt, widened, slot, flip, midTag } from "@t/mid";
                import { Box } from "@t/base";

                function fmtMarker(_x: number): string {
                    return "";
                }

                function boxMarker(): unknown {
                    return 0;
                }

                function constructMarker(_ctor: unknown, v: number): Box {
                    return new Box(v);
                }

                function callFn(f: (x: number) => string): string {
                    return f(7);
                }

                function callWidened(f: (flag: boolean) => number): number {
                    return f(false);
                }

                function makeWith(ctor: unknown): Box {
                    return constructMarker(ctor, 42);
                }

                function main(): string {
                    const before = `${slot}`;
                    flip();
                    const after = `${slot}`;
                    const direct = fmt("hi", 3);
                    const viaVal = callFn(fmtMarker);
                    const w1 = widened(false);
                    const w2 = callWidened(widened);
                    const b1 = new Box(5);
                    const b2 = makeWith(boxMarker());
                    return `${midTag} ${before} ${after} ${direct} ${viaVal} ${w1} ${w2} ${b1.value} ${b2.value} ${b2 instanceof Box}`;
                }
            "#;

            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let prelude_refs: Vec<_> = prelude.iter().collect();
            let host_refs: Vec<_> = host.iter().collect();
            let parsed = submilli_engine::EngineFrontEnd
                .parse_script(consumer_source.to_owned(), FileId(0));
            let direct_deps = [&mid.declaration, &base.declaration];
            let request = submilli_engine::ScriptRequest {
                dependencies: &direct_deps,
                ..submilli_engine::ScriptRequest::new(&prelude_refs, &host_refs)
            };
            let checked = parsed.check(&request).unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut ast = checked.typed_ast;
            // Lower `fmtMarker` -> `FunctionRef(@t/base#fmt)` and `boxMarker()`
            // -> `ClassValue(@t/base#Box)`, matching what `ts-rust` emits for an
            // overloaded function value and a class read as a constructor value.
            let fmt_marker = submilli_engine::mangle::package_symbol("main", "fmtMarker");
            let box_mangled = submilli_engine::mangle::package_symbol("@t/base", "Box");
            let mut rewrote_fmt = 0usize;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                if let TypedExprKind::FunctionRef { mangled, .. } = &mut expr.kind
                    && *mangled == fmt_marker
                {
                    *mangled = fmt_mangled.clone();
                    rewrote_fmt += 1;
                }
            }
            assert_eq!(rewrote_fmt, 1);
            assert_eq!(
                class_value_markers(&mut ast, &[("boxMarker", box_mangled)]),
                2
            );
            let ast = submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                .unwrap();

            let mut out = Vec::new();
            for order in [
                [&mid.declaration, &base.declaration],
                [&base.declaration, &mid.declaration],
            ] {
                let all_deps: Vec<_> = prelude
                    .iter()
                    .chain(host)
                    .chain(internal)
                    .chain(order)
                    .collect();
                let generated = submilli_engine::codegen::codegen_with_type_info(
                    consumer_source,
                    "reexport-runtime-sig.ts",
                    FileId(0),
                    &ast,
                    &all_deps,
                )
                .unwrap();

                let cfg = RuntimeConfig::default();
                let engine = cfg.engine().unwrap();
                let base_module = wasmtime::Module::new(&engine, &base.wasm).unwrap();
                let mid_module = wasmtime::Module::new(&engine, &mid.wasm).unwrap();
                let consumer_module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
                data.install_type_info(generated.type_info);
                let mut store = cfg.store_async(&engine, data).unwrap();
                let mut linker = wasmtime::Linker::new(&engine);
                let run_out = pollster::block_on(async {
                    submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                        .await
                        .unwrap();
                    submilli_engine::runtime::install_package_modules_async(
                        &mut linker,
                        &mut store,
                        &[
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &base_module,
                                declaration: &base.declaration,
                                type_info: &base.type_info,
                            },
                            submilli_engine::runtime::LinkedPackageModule {
                                module: &mid_module,
                                declaration: &mid.declaration,
                                type_info: &mid.type_info,
                            },
                        ],
                    )
                    .await
                    .unwrap();
                    let inst = submilli_engine::instantiate_program_async(
                        &linker,
                        &mut store,
                        &consumer_module,
                    )
                    .await
                    .unwrap();
                    submilli_engine::dispatch_main_async(&mut store, &inst)
                        .await
                        .unwrap()
                        .unwrap()
                });
                out.push(run_out);
            }
            out
        })
        .unwrap()
        .join()
        .unwrap();

    for result in &results {
        assert_eq!(result, "mid 1 two s:hi:3 n:7 7 7 5 42 true");
    }
}

fn rewrite_nn_return_cast(ast: &mut TypedAst, use_refined: bool, narrow_call_to_number: bool) {
    let t_param = ast
        .functions
        .iter()
        .find(|f| f.name.name == "nn")
        .unwrap()
        .params[0]
        .ty
        .clone();
    let target = if use_refined {
        Type::Refined {
            original: Box::new(t_param),
            ty: Box::new(Type::empty_object()),
        }
    } else {
        Type::Intersection(vec![t_param, Type::empty_object()])
    };
    ast.functions
        .iter_mut()
        .find(|f| f.name.name == "nn")
        .unwrap()
        .return_type = target.clone();
    if narrow_call_to_number {
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr_mut(id).unwrap();
            if let TypedExprKind::GenericCall { return_cast, .. } = &mut expr.kind {
                *return_cast = Some(Type::Number);
                expr.ty = Type::Number;
            }
        }
    }
    for id in ast.stmt_ids().unwrap() {
        let stmt = ast.try_stmt(id).unwrap();
        if let TypedStmtKind::Return(Some(val)) = stmt.kind {
            let val_expr = ast.try_expr(val).unwrap().clone();
            if matches!(val_expr.kind, TypedExprKind::LocalRef { .. }) {
                let cast_id = ast
                    .try_push_expr(TypedExpr {
                        kind: TypedExprKind::Cast {
                            value: val,
                            target_ty: target.clone(),
                            check: Some(Box::new(target.clone())),
                        },
                        span: val_expr.span,
                        ty: target.clone(),
                    })
                    .unwrap();
                ast.try_stmt_mut(id).unwrap().kind = TypedStmtKind::Return(Some(cast_id));
            }
        }
    }
}

fn rename_ctor_placeholder_method(ast: &mut TypedAst) {
    for decl in &mut ast.types {
        if let submilli_engine::TypedTypeDecl::Class(class) = decl {
            for m in &mut class.methods {
                if m.name.name == "ctor_placeholder" {
                    m.name.name = "constructor".into();
                }
            }
        }
    }
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr_mut(id).unwrap();
        if let TypedExprKind::MethodCall {
            member: submilli_engine::Member::Named(ident),
            ..
        } = &mut expr.kind
            && ident.name == "ctor_placeholder"
        {
            ident.name = "constructor".into();
        }
    }
}

#[test]
fn cast_null_to_generic_non_nullable_throws_type_error() {
    // SUB-2465: Checked casts to `T & {}` (both `Type::Refined` and
    // `Type::Intersection`) reject `null`, `undefined`, and values outside `T`
    // with a catchable `TypeError` instead of trapping on `null reference`.
    let make_source = |arg: &str| {
        format!(
            r#"
            function nn<T>(x: T): T {{
                return x;
            }}
            function main(): number {{
                try {{
                    const v = nn<number | null>({arg});
                    return v === null ? 1 : v;
                }} catch (e) {{
                    return e instanceof TypeError ? 2 : 3;
                }}
            }}
            "#
        )
    };

    for use_refined in [true, false] {
        for (arg, expected) in [
            ("null", "2"),
            ("5", "5"),
            ("\"hi\" as unknown as number | null", "2"),
        ] {
            let source = make_source(arg);
            let actual = run(&source, move |ast| {
                rewrite_nn_return_cast(ast, use_refined, true);
            });
            assert_eq!(actual, expected, "use_refined={use_refined}, arg={arg}");
        }
    }

    // Undefined is also rejected with TypeError.
    let undef_source = r#"
        function nn<T>(x: T): T {
            return x;
        }
        function main(): number {
            try {
                nn<number | undefined>(undefined);
                return 1;
            } catch (e) {
                return e instanceof TypeError ? 2 : 3;
            }
        }
    "#;
    assert_eq!(
        run(undef_source, |ast| {
            rewrite_nn_return_cast(ast, true, true);
        }),
        "2"
    );
}

#[test]
fn class_method_named_constructor_or_constructor_init_loads_and_dispatches() {
    // SUB-2490: Computed prototype methods named `constructor` or
    // `constructor_init` must neither duplicate the constructor's Wasm export
    // nor be hijacked by the constructor's `top_level_fns` entry at call sites.
    let source = r#"
        class C {
            v: number = 2;
            ctor_placeholder(): number {
                return 1;
            }
            constructor_init(): number {
                return 3;
            }
        }
        function main(): string {
            const c = new C();
            return String(c.ctor_placeholder()) + " " + String(c.v) + " " + String(c.constructor_init());
        }
    "#;
    assert_eq!(run(source, rename_ctor_placeholder_method), "1 2 3");
}

#[test]
fn checked_cast_empty_object_and_non_primitive_with_unknown_in_runtime_type_tests() {
    // SUB-2465: When `unknown` is registered in `runtime_type_tests` (e.g. via
    // `unknown[]`), checked casts to `{}`, `object`, and `T & {}` must not be
    // shadowed by `Shape(Type::Unknown)`.
    let source = r#"
        function nn<T>(x: T): T {
            return x;
        }
        function main(): string {
            const keepUnknown: unknown[] = [1, "a", null];
            const out: string[] = [String(keepUnknown.length)];
            const uNull: unknown = null;
            const uUndef: unknown = undefined;
            const uNum: unknown = 5;
            const uObj: unknown = { a: 1 };
            try {
                const _a: {} = uNull as {};
                out.push("empty-null-ok");
            } catch (e) {
                out.push(e instanceof TypeError ? "empty-null-te" : "empty-null-other");
            }
            try {
                const _b: {} = uUndef as {};
                out.push("empty-undef-ok");
            } catch (e) {
                out.push(e instanceof TypeError ? "empty-undef-te" : "empty-undef-other");
            }
            const okEmpty: {} = uNum as {};
            out.push(String(okEmpty));
            try {
                const _c: object = uNum as object;
                out.push("obj-num-ok");
            } catch (e) {
                out.push(e instanceof TypeError ? "obj-num-te" : "obj-num-other");
            }
            try {
                const _d: object = uNull as object;
                out.push("obj-null-ok");
            } catch (e) {
                out.push(e instanceof TypeError ? "obj-null-te" : "obj-null-other");
            }
            const okObj: object = uObj as object;
            out.push(JSON.stringify(okObj));
            try {
                nn<number | null>(null);
                out.push("refined-null-ok");
            } catch (e) {
                out.push(e instanceof TypeError ? "refined-null-te" : "refined-null-other");
            }
            out.push(String(nn<number | null>(7)));
            return out.join("|");
        }
    "#;
    assert_eq!(
        run(source, |ast| {
            rewrite_nn_return_cast(ast, true, false);
        }),
        "3|empty-null-te|empty-undef-te|5|obj-num-te|obj-null-te|{\"a\":1}|refined-null-te|7"
    );
}

#[test]
fn cross_package_class_method_named_constructor_and_constructor_init() {
    // SUB-2490: Exporting a class with a `constructor(x: number)` plus methods
    // named `constructor` and `constructor_init` must not collide in
    // `runtime_functions`, Wasm exports, or consumer imports/subclasses.
    use submilli_engine::FrontEnd;
    use submilli_engine::front_end::EngineFrontEnd;
    use submilli_engine::runtime::{
        LinkedPackageModule, RuntimeConfig, StoreData, Vfs, install_package_modules_async,
        install_runtime_async, install_tenant_limits,
    };
    use submilli_engine::{
        ModulePath, PackageSourceModule, Sources, compile_package, dispatch_main_async,
    };
    use wasmtime::{Linker, Module};

    let lib_name = "@test/ctor-method-base";
    let base_source = r#"
        /** Base class with computed `constructor` and `constructor_init` methods. */
        export class Base {
            v: number;
            constructor(x: number) {
                this.v = x;
            }
            ctor_placeholder(): number {
                return this.v + 1;
            }
            constructor_init(): number {
                return this.v + 2;
            }
        }
    "#;
    let consumer_source = r#"
        import { Base } from "@test/ctor-method-base";

        class Sub extends Base {
            constructor(x: number) {
                super(x * 2);
            }
        }

        function main(): string {
            const b = new Base(10);
            const s = new Sub(10);
            return [
                String(b.v),
                String(b.ctor_placeholder()),
                String(b.constructor_init()),
                String(s.v),
                String(s.ctor_placeholder()),
                String(s.constructor_init()),
            ].join("|");
        }
    "#;
    let output = std::thread::Builder::new()
        .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
        .spawn(move || {
            let (prelude, host, internal) =
                submilli_engine::runtime::prelude::cached_runtime_package_declarations();
            let runtime_deps: Vec<_> = prelude.iter().chain(host).chain(internal).collect();
            let stdlib = submilli_engine::runtime::stdlib_package_declarations();
            let stdlib_refs: Vec<_> = stdlib.iter().collect();

            let lib_modules = [PackageSourceModule {
                path: ModulePath::from("lib"),
                source: base_source,
            }];
            let mut lib_decl =
                compile_package(lib_name, ModulePath::from("lib"), &lib_modules, &[])
                    .expect("placeholder lib package compiles")
                    .declaration;
            let (mut lib_ast, lib_diags) = submilli_engine::compile::typecheck_package_to_typed_ast(
                lib_name,
                ModulePath::from("lib"),
                &lib_modules,
            );
            assert!(lib_diags.is_empty(), "{lib_diags:?}");
            rename_ctor_placeholder_method(&mut lib_ast);
            let lib_ast =
                submilli_engine::desugar(submilli_engine::capture(lib_ast).unwrap(), FileId(0))
                    .unwrap();
            let (lib_sources, _) = Sources::single("lib.ts", base_source).unwrap();
            let lib_gen = submilli_engine::codegen::codegen_package_with_type_info(
                &lib_sources,
                FileId(0),
                &lib_ast,
                &runtime_deps,
            )
            .unwrap();
            lib_decl.runtime_functions = lib_gen.runtime_functions;

            // Typecheck consumer against `ctor_placeholder`, then rename both
            // the declaration and the consumer AST to `constructor` before codegen.
            let deps_slice = [&lib_decl];
            let mut request = submilli_engine::front_end::script_request(&stdlib_refs);
            request.dependencies = &deps_slice;
            let checked = EngineFrontEnd
                .parse_script(consumer_source.to_string(), FileId(0))
                .check(&request)
                .unwrap();
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
            let mut app_ast = checked.typed_ast;
            rename_ctor_placeholder_method(&mut app_ast);
            for sym in lib_decl
                .types
                .values_mut()
                .chain(lib_decl.runtime_types.values_mut())
            {
                if let submilli_engine::TypeKind::Class { methods, .. } = &mut sym.kind
                    && let Some(sig) = methods.remove("ctor_placeholder")
                {
                    methods.insert("constructor".into(), sig);
                }
            }

            let app_ast =
                submilli_engine::desugar(submilli_engine::capture(app_ast).unwrap(), FileId(0))
                    .unwrap();
            let mut app_deps = runtime_deps;
            app_deps.push(&lib_decl);
            let app_gen = submilli_engine::codegen::codegen_with_type_info(
                consumer_source,
                "app.ts",
                FileId(0),
                &app_ast,
                &app_deps,
            )
            .unwrap();

            let config = RuntimeConfig::default();
            let engine = config.engine_async().unwrap();
            let data = StoreData::with_vfs("cross-pkg".into(), Vfs::none());
            let mut store = config.store_async(&engine, data).unwrap();
            install_tenant_limits(&mut store);
            let mut linker = Linker::new(&engine);
            let lib_mod = Module::new(&engine, &lib_gen.wasm).unwrap();
            let app_mod = Module::new(&engine, &app_gen.wasm).unwrap();
            let linked = [LinkedPackageModule {
                module: &lib_mod,
                declaration: &lib_decl,
                type_info: &lib_gen.type_info,
            }];
            pollster::block_on(async {
                install_runtime_async(&mut linker, &mut store)
                    .await
                    .unwrap();
                install_package_modules_async(&mut linker, &mut store, &linked)
                    .await
                    .unwrap();
                store
                    .data_mut()
                    .install_type_info(app_gen.type_info.clone());
                let instance = linker
                    .instantiate_async(&mut store, &app_mod)
                    .await
                    .unwrap();
                dispatch_main_async(&mut store, &instance)
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(output, "10|11|12|20|21|22");
}

/// SUB-2676: a package class whose static setter writes its own static field
/// widens that static field global in `runtime_globals`. A consumer reading
/// the static field must lower `TypeKind::Class::static_fields` from
/// `runtime_globals` so its global import and function return types match the
/// producer for both primitive (`number`) and reference (`string`) fields.
#[test]
fn static_setter_writes_static_field_across_package_boundary() {
    let package_source = r#"
        export class Settings {
            static level: number = 1;

            static sa_set_named(v: string): void {
                Settings.level = v.length;
            }
        }

        export class Base {
            static t: string = "bt";

            static sa_set_shown(v: string): void {
                Base.t = v;
            }
        }
    "#;

    let compile_pkg = |front_end: &dyn submilli_engine::FrontEnd| {
        let modules = [submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source: package_source,
        }];
        let stdlib = submilli_engine::Stdlib::core().package_declarations();
        let stdlib: Vec<_> = stdlib.iter().collect();
        let sources = submilli_engine::compile::package_sources(&modules).unwrap();
        let package_modules = submilli_engine::compile::package_modules(&sources);
        let runtime = submilli_engine::runtime_declarations();
        let config = std::collections::BTreeMap::new();
        submilli_engine::compile::compile_package_request(
            front_end,
            &submilli_engine::PackageRequest {
                name: "@test/lib",
                root_module: &submilli_engine::ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: submilli_engine::PackageSurface::Public,
            },
        )
        .expect("compile static-setter-writes-field package")
    };

    let package = compile_pkg(&StaticAccessorsFrontEnd);
    let placeholder_declaration = compile_pkg(&submilli_engine::EngineFrontEnd).declaration;

    let run_consumer = |consumer_source: &'static str, expected_rewrites: usize| {
        let package_decl = package.declaration.clone();
        let package_wasm = package.wasm.clone();
        let package_type_info = package.type_info.clone();
        let placeholder_decl = placeholder_declaration.clone();
        std::thread::Builder::new()
            .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
            .spawn(move || {
                let (prelude, host, internal) =
                    submilli_engine::runtime::prelude::cached_runtime_package_declarations();
                let stdlib = submilli_engine::runtime::stdlib_package_declarations();
                let stdlib: Vec<_> = stdlib.iter().collect();
                let dependencies = [&placeholder_decl];
                let mut request = submilli_engine::script_request(&stdlib);
                request.dependencies = &dependencies;
                let checked = submilli_engine::FrontEnd::parse_script(
                    &submilli_engine::EngineFrontEnd,
                    consumer_source.to_string(),
                    FileId(0),
                )
                .check(&request)
                .unwrap();
                assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

                let mut ast = checked.typed_ast;
                let mut rewritten = 0usize;
                for id in ast.expr_ids().unwrap() {
                    if let TypedExprKind::Call { mangled, .. } =
                        &mut ast.try_expr_mut(id).unwrap().kind
                        && let Some(renamed) = remap_static_accessor_mangled(mangled)
                    {
                        *mangled = renamed;
                        rewritten += 1;
                    }
                }
                assert_eq!(rewritten, expected_rewrites);

                let ast =
                    submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                        .unwrap();
                let all_deps: Vec<_> = prelude
                    .iter()
                    .chain(host)
                    .chain(internal)
                    .chain(std::iter::once(&package_decl))
                    .collect();
                let generated = submilli_engine::codegen::codegen_with_type_info(
                    consumer_source,
                    "static-setter-writes-field.ts",
                    FileId(0),
                    &ast,
                    &all_deps,
                )
                .unwrap();

                let cfg = RuntimeConfig::default();
                let engine = cfg.engine().unwrap();
                let mut data = submilli_engine::runtime::StoreData::with_tempdir().unwrap();
                data.install_type_info(generated.type_info);
                let mut store = cfg.store_async(&engine, data).unwrap();
                let mut linker = wasmtime::Linker::new(&engine);
                let package_module = wasmtime::Module::new(&engine, &package_wasm).unwrap();
                pollster::block_on(async {
                    submilli_engine::runtime::install_runtime_async(&mut linker, &mut store)
                        .await
                        .unwrap();
                    submilli_engine::runtime::install_package_modules_async(
                        &mut linker,
                        &mut store,
                        &[submilli_engine::runtime::LinkedPackageModule {
                            module: &package_module,
                            declaration: &package_decl,
                            type_info: &package_type_info,
                        }],
                    )
                    .await
                    .unwrap();
                    let module = wasmtime::Module::new(&engine, &generated.wasm).unwrap();
                    let inst =
                        submilli_engine::instantiate_program_async(&linker, &mut store, &module)
                            .await
                            .unwrap();
                    submilli_engine::dispatch_main_async(&mut store, &inst)
                        .await
                        .unwrap()
                        .unwrap()
                })
            })
            .unwrap()
            .join()
            .unwrap()
    };

    // Direct numeric field return (used to fail Wasm load: expected ref, found f64).
    assert_eq!(
        run_consumer(
            r#"
                import { Settings } from "@test/lib";
                function main(): number { return Settings.level; }
            "#,
            0,
        ),
        "1"
    );

    // Full SUB-2676 script: read before, write via static setter, read after.
    assert_eq!(
        run_consumer(
            r#"
                import { Settings } from "@test/lib";
                function main(): string {
                    const before = Settings.level;
                    Settings.sa_set_named("abc");
                    return `${before} ${Settings.level}`;
                }
            "#,
            1,
        ),
        "1 3"
    );

    // String static field symptom from SUB-2676 comment (used to fail linking
    // with "imported global type mismatch").
    assert_eq!(
        run_consumer(
            r#"
                import { Base } from "@test/lib";
                function main(): string { return Base.t; }
            "#,
            0,
        ),
        "bt"
    );

    assert_eq!(
        run_consumer(
            r#"
                import { Base } from "@test/lib";
                function main(): string {
                    const before = Base.t;
                    Base.sa_set_shown("updated");
                    return `${before} ${Base.t}`;
                }
            "#,
            1,
        ),
        "bt updated"
    );
}

/// SUB-2357: writing a named property onto an intersection containing a built-in
/// array (`number[] & { tag?: string }`, `string[] & { tag?: string }`, tuples,
/// array-intersection unions, and aliased array intersections) via `AssignField`,
/// `AssignIndex` (string literal, literal union, or string enum), or
/// `PostfixUnary` is rejected at type check, while `length` and canonical index
/// writes keep working.
#[test]
fn array_intersection_named_property_write_reports_a_typecheck_error() {
    let tag_object = Type::Object {
        fields: std::collections::BTreeMap::from([(
            "tag".to_string(),
            submilli_engine::ObjectField {
                ty: Type::String,
                optional: true,
                readonly: false,
                method: false,
            },
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let number_array_intersection = Type::intersection(vec![
        Type::Array(Box::new(Type::Number)),
        tag_object.clone(),
    ]);
    let string_array_intersection = Type::intersection(vec![
        Type::Array(Box::new(Type::String)),
        tag_object.clone(),
    ]);
    let tuple_intersection = Type::intersection(vec![
        Type::Tuple(submilli_engine::TupleType {
            elements: vec![Type::Number, Type::String],
            optional: 0,
            variadic: None,
        }),
        tag_object.clone(),
    ]);
    let union_of_array_intersections = Type::union(vec![
        number_array_intersection.clone(),
        string_array_intersection.clone(),
    ]);
    let alias_mangled = submilli_engine::mangle::package_symbol("main", "TaggedNumbers");
    let aliased_array_intersection = Type::AliasRef {
        package: submilli_engine::Package("main".to_string()),
        name: "TaggedNumbers".to_string(),
        mangled: alias_mangled,
        args: Vec::new(),
    };

    for (label, receiver_ty) in [
        (
            "number[] & { tag?: string }",
            number_array_intersection.clone(),
        ),
        ("string[] & { tag?: string }", string_array_intersection),
        ("[number, string] & { tag?: string }", tuple_intersection),
        ("union of array intersections", union_of_array_intersections),
        ("aliased array intersection", aliased_array_intersection),
    ] {
        let source = r#"
            type TaggedNumbers = number[];
            function write(a: unknown, v: string): void {}
            function f(x: unknown): number {
                write(x, "t");
                return 0;
            }
            function main(): number {
                return f([1, 2, 3]);
            }
        "#;
        submilli_engine::compiler_thread::run(|| {
            let (mut ast, diagnostics) =
                submilli_engine::compile::typecheck_to_typed_ast(source, FileId(0));
            assert!(diagnostics.is_empty(), "{label}: {diagnostics:?}");
            for decl in &mut ast.types {
                if let submilli_engine::TypedTypeDecl::Alias(alias) = decl
                    && alias.name.name == "TaggedNumbers"
                {
                    alias.ty = number_array_intersection.clone();
                }
            }
            for id in ast.expr_ids().unwrap() {
                if matches!(
                    &ast.try_expr(id).unwrap().kind,
                    TypedExprKind::LocalRef { ident, .. } if ident.name == "x"
                ) {
                    ast.try_expr_mut(id).unwrap().ty = receiver_ty.clone();
                }
            }
            assert_eq!(replace_field_write_markers(&mut ast, "tag"), 1);
            let diagnostics = submilli_engine::typechecker::rules::check_script_submilli(&ast, &[])
                .expect("check array intersection write");
            assert!(
                diagnostics.iter().any(|diagnostic| {
                    diagnostic.severity == submilli_engine::Severity::Error
                        && diagnostic
                            .message
                            .contains("cannot assign to named property `tag` on an array")
                }),
                "{label}: expected array named-property error, got {diagnostics:?}"
            );
            Ok(())
        })
        .unwrap();
    }

    // Writing `"0"`, `"length"`, or a narrowed string-enum member (`Keys.Len`)
    // via `AssignIndex` stays allowed; writing `"tag"`, a literal union
    // `"tag" | "extra"`, or a full string enum `Keys` onto
    // `number[] & { tag?: string }` is rejected.
    let index_source = r#"
        enum Keys { Len = "length", Tag = "tag" }
        function f(
            x: Record<string, unknown>,
            u: "tag" | "extra",
            k: Keys,
            lenKey: Keys.Len,
        ): void {
            x["0"] = 1;
            x["length"] = 1;
            x[lenKey] = 1;
            x["tag"] = "t";
            x[u] = "t";
            x[k] = "t";
            x[Keys.Tag] = "t";
        }
        function main(): void {
            f({}, "tag", Keys.Tag, Keys.Len);
        }
    "#;
    submilli_engine::compiler_thread::run(|| {
        let (mut ast, diagnostics) =
            submilli_engine::compile::typecheck_to_typed_ast(index_source, FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for id in ast.expr_ids().unwrap() {
            if matches!(
                &ast.try_expr(id).unwrap().kind,
                TypedExprKind::LocalRef { ident, .. } if ident.name == "x"
            ) {
                ast.try_expr_mut(id).unwrap().ty = number_array_intersection.clone();
            }
        }
        let diagnostics = submilli_engine::typechecker::rules::check_script_submilli(&ast, &[])
            .expect("check AssignIndex on array intersection");
        assert_eq!(
            diagnostics.len(),
            4,
            "expected exactly 4 named-index diagnostics (allowing \"0\" and \"length\"), got {diagnostics:?}"
        );
        assert!(
            diagnostics.iter().all(|diagnostic| {
                diagnostic.severity == submilli_engine::Severity::Error
                    && diagnostic
                        .message
                        .contains("cannot assign to named property `")
                    && diagnostic.message.contains("on an array")
            }),
            "{diagnostics:?}"
        );
        Ok(())
    })
    .unwrap();

    // `AssignField` for `length` stays allowed, while `PostfixUnary(Field)` for
    // a named property (`x.count++`) is rejected on an array intersection.
    let field_and_postfix = r#"
        function write(a: unknown, v: unknown): void {}
        function f(x: { count: number }): number {
            write(x, 1);
            return x.count++;
        }
        function main(): number {
            return f({ count: 0 });
        }
    "#;
    submilli_engine::compiler_thread::run(|| {
        let (mut ast, diagnostics) =
            submilli_engine::compile::typecheck_to_typed_ast(field_and_postfix, FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for id in ast.expr_ids().unwrap() {
            if matches!(
                &ast.try_expr(id).unwrap().kind,
                TypedExprKind::LocalRef { ident, .. } if ident.name == "x"
            ) {
                ast.try_expr_mut(id).unwrap().ty = number_array_intersection.clone();
            }
        }
        assert_eq!(replace_field_write_markers(&mut ast, "length"), 1);
        let diagnostics = submilli_engine::typechecker::rules::check_script_submilli(&ast, &[])
            .expect("check length write and postfix field write on array intersection");
        assert_eq!(
            diagnostics.len(),
            1,
            "expected only postfix `count` diagnostic (length allowed), got {diagnostics:?}"
        );
        assert!(
            diagnostics[0]
                .message
                .contains("cannot assign to named property `count` on an array"),
            "{diagnostics:?}"
        );
        Ok(())
    })
    .unwrap();
}

/// SUB-2391: `Object.assign` onto an array (including an array intersection)
/// rejects sources with own enumerable named properties for both scripts and
/// packages, while allowing package classes with only non-enumerable prototype
/// accessors (`get`/`set`).
#[test]
fn object_assign_named_property_onto_array_reports_a_typecheck_error() {
    let script_source = r#"
        function f(a: unknown): void {
            Object.assign(a, { extra: 3 });
        }
        function main(): void {
            f([1, 2]);
        }
    "#;
    let array_intersection = Type::intersection(vec![
        Type::Array(Box::new(Type::Number)),
        Type::Object {
            fields: std::collections::BTreeMap::from([(
                "tag".to_string(),
                submilli_engine::ObjectField {
                    ty: Type::String,
                    optional: true,
                    readonly: false,
                    method: false,
                },
            )]),
            index: None,
            more_indexes: Vec::new(),
        },
    ]);
    submilli_engine::compiler_thread::run(|| {
        let (mut ast, diagnostics) =
            submilli_engine::compile::typecheck_to_typed_ast(script_source, FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for id in ast.expr_ids().unwrap() {
            if matches!(
                &ast.try_expr(id).unwrap().kind,
                TypedExprKind::LocalRef { ident, .. } if ident.name == "a"
            ) {
                ast.try_expr_mut(id).unwrap().ty = array_intersection.clone();
            }
        }
        let diagnostics = submilli_engine::typechecker::rules::check_script_submilli(&ast, &[])
            .expect("check Object.assign onto array intersection");
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == submilli_engine::Severity::Error
                    && diagnostic.message.contains(
                        "cannot assign named property `extra` onto an array with `Object.assign`",
                    )
            }),
            "{diagnostics:?}"
        );

        // Also verify optional-chained `ObjectConstructor#assign` (which an
        // alternate front end can emit as `TypedChainPart::MethodCall`).
        let mut optional_chain_ast = ast.clone();
        let mut wrapped = 0usize;
        for id in optional_chain_ast.expr_ids().unwrap() {
            let expr = optional_chain_ast.try_expr(id).unwrap().clone();
            if let TypedExprKind::GenericMethodCall {
                receiver,
                iface,
                member,
                type_args,
                args,
                ..
            } = expr.kind
            {
                optional_chain_ast.try_expr_mut(id).unwrap().kind = TypedExprKind::OptionalChain {
                    base: receiver,
                    parts: vec![submilli_engine::TypedChainPart::MethodCall {
                        iface,
                        member,
                        type_args,
                        args: args.into_iter().map(|arg| arg.expr).collect(),
                        optional: true,
                        result_ty: expr.ty,
                        span: expr.span,
                    }],
                };
                wrapped += 1;
            }
        }
        assert_eq!(wrapped, 1);
        let diagnostics =
            submilli_engine::typechecker::rules::check_script_submilli(&optional_chain_ast, &[])
                .expect("check optional-chained Object.assign onto array");
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == submilli_engine::Severity::Error
                    && diagnostic.message.contains(
                        "cannot assign named property `extra` onto an array with `Object.assign`",
                    )
            }),
            "{diagnostics:?}"
        );
        Ok(())
    })
    .unwrap();

    // Package path (`check_package_submilli` / `Declared::Symbol`): a package
    // class with only prototype accessors (`OnlyGetter`) is allowed as a source
    // for `Object.assign(array, ...)`, whereas a package class with an own data
    // field (`WithField`) is rejected.
    let compile_pkg = |source: &str| {
        let modules = [submilli_engine::compile::PackageSourceModule {
            path: submilli_engine::ModulePath::from("lib"),
            source,
        }];
        let stdlib = submilli_engine::Stdlib::core().package_declarations();
        let stdlib: Vec<_> = stdlib.iter().collect();
        let sources = submilli_engine::compile::package_sources(&modules).unwrap();
        let package_modules = submilli_engine::compile::package_modules(&sources);
        let runtime = submilli_engine::runtime_declarations();
        let config = std::collections::BTreeMap::new();
        submilli_engine::compile::compile_package_request(
            &submilli_engine::EngineFrontEnd,
            &submilli_engine::PackageRequest {
                name: "@test/assign-arr",
                root_module: &submilli_engine::ModulePath::from("lib"),
                modules: &package_modules,
                sources: &sources,
                prelude: runtime.prelude,
                host: runtime.host,
                stdlib: &stdlib,
                dependencies: &[],
                transitive: &[],
                config: Some(&config),
                surface: submilli_engine::PackageSurface::Public,
            },
        )
    };

    let allowed_pkg = compile_pkg(
        r#"
            export class OnlyGetter {
                get extra(): number {
                    return 1;
                }
            }

            export function copyGetter(): number {
                const a: number[] = [1, 2];
                Object.assign(a, new OnlyGetter());
                return a.length;
            }
        "#,
    );
    assert!(
        allowed_pkg.is_ok(),
        "package class with only prototype getter should be allowed in Object.assign onto array: {:?}",
        allowed_pkg.err()
    );

    let rejected_pkg = compile_pkg(
        r#"
            export class WithField {
                extra: number = 1;
            }

            export function copyField(): number {
                const a: number[] = [1, 2];
                Object.assign(a, new WithField());
                return a.length;
            }
        "#,
    );
    let err = rejected_pkg.expect_err("package class with enumerable field must be rejected");
    assert!(
        err.diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == submilli_engine::Severity::Error
                && diagnostic.message.contains(
                    "cannot assign named property `extra` onto an array with `Object.assign`",
                )
        }),
        "{:?}",
        err.diagnostics
    );
}

/// Rewrites every `Object.assign` call as a front end that picks TypeScript's
/// fixed-arity overloads emits it: the sources as separate arguments, not
/// packed into the rest array. `chained` makes each one an optional chain.
fn unpack_object_assign_calls(ast: &mut TypedAst, chained: bool) -> usize {
    let mut unpacked = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        let TypedExprKind::GenericMethodCall {
            receiver,
            iface,
            member,
            type_args,
            args,
            type_predicate,
            private_name,
            ..
        } = expr.kind
        else {
            continue;
        };
        if iface != submilli_engine::mangle::prelude("ObjectConstructor")
            || !member.key().is_named("assign")
        {
            continue;
        }
        let key = (expr.span.file.0, expr.span.start, expr.span.end);
        assert!(ast.rest_packed_calls.remove(&key));
        let TypedExprKind::ArrayLiteral { elements, .. } =
            ast.try_expr(args[1].expr).unwrap().kind.clone()
        else {
            panic!("expected the packed rest array");
        };
        let mut args = vec![args[0].expr];
        args.extend(elements.iter().map(TypedArrayElement::expr_id));
        ast.try_expr_mut(id).unwrap().kind = if chained {
            TypedExprKind::OptionalChain {
                base: receiver,
                parts: vec![submilli_engine::TypedChainPart::MethodCall {
                    iface,
                    member,
                    type_args,
                    args,
                    optional: false,
                    result_ty: expr.ty,
                    span: expr.span,
                }],
            }
        } else {
            TypedExprKind::MethodCall {
                receiver,
                iface,
                member,
                args,
                type_predicate,
                private_name,
            }
        };
        unpacked += 1;
    }
    unpacked
}

/// SUB-2694: a call of a fixed-arity `Object.assign` overload, or of
/// `Array.from` without `mapFn`, adapts its arguments to the host ABI.
#[test]
fn overloaded_object_assign_and_array_from_adapt_to_host_abi() {
    let assign_source = r#"
        function main(): string {
            const o1: { a: number } = { a: 1 };
            const r1 = Object.assign(o1);
            const o2: { a: number } = { a: 1 };
            const r2 = Object.assign(o2, { b: 2 });
            const o3: { a: number } = { a: 1 };
            const r3 = Object.assign(o3, { b: 2 }, { c: 3 });
            const o5: { a: number } = { a: 1 };
            const r5 = Object.assign(o5, { b: 2 }, { c: 3 }, { d: 4 }, { e: 5 });
            const arr: number[] = [1, 2];
            Object.assign(arr, [9]);
            return [r1.a, r2.b, r3.c, r5.e, arr[0], arr[1]].join("|");
        }
    "#;
    let expected = "1|2|3|5|9|2";
    assert_eq!(run(assign_source, |_| {}), expected);
    for chained in [false, true] {
        assert_eq!(
            run(assign_source, move |ast| assert_eq!(
                unpack_object_assign_calls(ast, chained),
                5
            )),
            expected
        );
    }

    let from_source = r#"
        function main(): string {
            return Array.from(new Set<string>(["x", "y"])).join(",");
        }
    "#;
    assert_eq!(
        run(from_source, |ast| {
            let mut stripped = 0;
            for id in ast.expr_ids().unwrap() {
                let undefined =
                    |ast: &TypedAst, id| ast.try_expr(id).unwrap().ty == Type::Undefined;
                let kind = ast.try_expr(id).unwrap().kind.clone();
                let omits = |iface: &submilli_engine::MangledName,
                             member: &submilli_engine::Member| {
                    *iface == submilli_engine::mangle::prelude("ArrayConstructor")
                        && member.key().is_named("from")
                };
                match kind {
                    TypedExprKind::GenericMethodCall {
                        iface,
                        member,
                        args,
                        ..
                    } if omits(&iface, &member) && undefined(ast, args[1].expr) => {
                        let TypedExprKind::GenericMethodCall { args, .. } =
                            &mut ast.try_expr_mut(id).unwrap().kind
                        else {
                            unreachable!()
                        };
                        args.pop();
                        stripped += 1;
                    }
                    TypedExprKind::MethodCall {
                        iface,
                        member,
                        args,
                        ..
                    } if omits(&iface, &member) && undefined(ast, args[1]) => {
                        let TypedExprKind::MethodCall { args, .. } =
                            &mut ast.try_expr_mut(id).unwrap().kind
                        else {
                            unreachable!()
                        };
                        args.pop();
                        stripped += 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(stripped, 1);
        }),
        "x,y"
    );

    // Omitting a trailing `OmittedNumber` default (`Array#lastIndexOf` defaults
    // to `Infinity` when omitted vs `0` when passed `undefined`) must emit the
    // omitted value, and omitting a required non-defaulted parameter must fail
    // codegen cleanly rather than fabricating `undefined`.
    let omitted_default_source = r#"
        function main(): string {
            const xs: number[] = [1, 2, 1];
            return String(xs.lastIndexOf(1));
        }
    "#;
    assert_eq!(
        run(omitted_default_source, |ast| {
            let mut stripped = 0usize;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                if let TypedExprKind::GenericMethodCall {
                    receiver,
                    iface,
                    member,
                    type_args,
                    mut args,
                    return_cast,
                    type_predicate,
                    private_name,
                } = expr.kind
                    && iface == submilli_engine::mangle::prelude("Array")
                    && member.key().is_named("lastIndexOf")
                    && args.len() == 2
                {
                    args.pop();
                    ast.try_expr_mut(id).unwrap().kind = TypedExprKind::GenericMethodCall {
                        receiver,
                        iface,
                        member,
                        type_args,
                        args,
                        return_cast,
                        type_predicate,
                        private_name,
                    };
                    stripped += 1;
                }
            }
            assert_eq!(stripped, 1);
        }),
        "2"
    );

    let missing_required_source = r#"
        function main(): string {
            return String(Object.hasOwn({ a: 1 }, "a"));
        }
    "#;
    submilli_engine::compiler_thread::run(|| {
        let (mut ast, diagnostics) =
            submilli_engine::compile::typecheck_to_typed_ast(missing_required_source, FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let mut stripped = 0usize;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr(id).unwrap().clone();
            if let TypedExprKind::GenericMethodCall {
                receiver,
                iface,
                member,
                type_args,
                mut args,
                return_cast,
                type_predicate,
                private_name,
            } = expr.kind
                && iface == submilli_engine::mangle::prelude("ObjectConstructor")
                && member.key().is_named("hasOwn")
                && args.len() == 2
            {
                args.pop();
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::GenericMethodCall {
                    receiver,
                    iface,
                    member,
                    type_args,
                    args,
                    return_cast,
                    type_predicate,
                    private_name,
                };
                stripped += 1;
            }
        }
        assert_eq!(stripped, 1);
        let ast =
            submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0)).unwrap();
        let (prelude, host, internal) =
            submilli_engine::runtime::prelude::cached_runtime_package_declarations();
        let dependencies: Vec<_> = prelude.iter().chain(host).chain(internal).collect();
        let err = submilli_engine::codegen::codegen_with_type_info(
            missing_required_source,
            "missing-required.ts",
            FileId(0),
            &ast,
            &dependencies,
        )
        .expect_err("omitting a required host parameter must fail codegen, not emit a trap");
        assert!(
            err.to_string().contains("call ABI argument count mismatch"),
            "unexpected error: {err}"
        );
        Ok(())
    })
    .unwrap();

    // Omitting a trailing `OmittedString` default (`String()` defaults to `""`
    // when omitted vs `"undefined"` when passed explicit `undefined`) must emit
    // the empty string, not `"undefined"`.
    let omitted_string_source = r#"
        function main(): string {
            return "[" + String() + "]";
        }
    "#;
    assert_eq!(
        run(omitted_string_source, |ast| {
            let mut stripped = 0usize;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr(id).unwrap().clone();
                if let TypedExprKind::GenericMethodCall {
                    receiver,
                    iface,
                    member,
                    type_args,
                    mut args,
                    return_cast,
                    type_predicate,
                    private_name,
                } = expr.kind
                    && iface == submilli_engine::mangle::prelude("StringConstructor")
                    && member.is_call_signature()
                    && args.len() == 1
                {
                    args.pop();
                    ast.try_expr_mut(id).unwrap().kind = TypedExprKind::GenericMethodCall {
                        receiver,
                        iface,
                        member,
                        type_args,
                        args,
                        return_cast,
                        type_predicate,
                        private_name,
                    };
                    stripped += 1;
                }
            }
            assert_eq!(stripped, 1);
        }),
        "[]"
    );
}

/// Types an optional chain's `filter`, `find` or `findLast` call by its
/// callback's type predicate, as TypeScript's predicate overloads do.
fn narrow_chained_predicate_call(ast: &mut TypedAst) {
    let mut narrowed = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        let TypedExprKind::OptionalChain { base, mut parts } = expr.kind else {
            continue;
        };
        let Some(submilli_engine::TypedChainPart::MethodCall {
            member,
            args,
            result_ty,
            ..
        }) = parts.last_mut()
        else {
            continue;
        };
        let guard = ast.try_expr(args[0]).unwrap().ty.clone();
        let Type::Function {
            predicate: Some(predicate),
            ..
        } = guard.peel()
        else {
            panic!("expected a type guard");
        };
        let asserted = predicate.asserted_type.clone();
        *result_ty = if member.key().is_named("filter") {
            Type::Array(Box::new(asserted))
        } else {
            Type::union(vec![asserted, Type::Undefined])
        };
        let ty = Type::union(vec![result_ty.clone(), Type::Undefined]);
        let node = ast.try_expr_mut(id).unwrap();
        node.kind = TypedExprKind::OptionalChain { base, parts };
        node.ty = ty;
        narrowed += 1;
    }
    assert_eq!(narrowed, 1);
}

/// SUB-2694: an `Array#filter`, `#find` or `#findLast` call typed by a type
/// predicate that lies must trap, also where the front end puts no cast around
/// the call: on an optional chain, or as a bare method call.
#[test]
fn lying_array_predicate_traps_across_optional_chains_enums_and_unwrapped_calls() {
    let make_guard_lie = |ast: &mut TypedAst| {
        let mut rewritten = 0usize;
        let bodies: Vec<_> = ast
            .functions
            .iter()
            .filter(|func| func.name.name.starts_with("lie"))
            .map(|func| func.body)
            .collect();
        for body_id in bodies {
            let body = ast.try_stmt(body_id).unwrap().clone();
            let TypedStmtKind::Block(stmts) = body.kind else {
                continue;
            };
            for stmt_id in stmts {
                if let TypedStmtKind::Return(Some(ret_expr)) = ast.try_stmt(stmt_id).unwrap().kind {
                    ast.try_expr_mut(ret_expr).unwrap().kind = TypedExprKind::Boolean(true);
                    rewritten += 1;
                }
            }
        }
        assert_eq!(rewritten, 1);
    };

    let assert_traps = |label: &str, source: &str, prepare: fn(&mut TypedAst)| {
        let source = source.to_owned();
        let Err(err) = std::thread::Builder::new()
            .stack_size(submilli_engine::compiler_limits::COMPILER_STACK_BYTES)
            .spawn(move || {
                let (mut ast, diagnostics) =
                    submilli_engine::compile::typecheck_to_typed_ast(&source, FileId(0));
                assert!(diagnostics.is_empty(), "{diagnostics:?}");
                make_guard_lie(&mut ast);
                prepare(&mut ast);
                let ast =
                    submilli_engine::desugar(submilli_engine::capture(ast).unwrap(), FileId(0))
                        .unwrap();
                let (prelude, host, internal) =
                    submilli_engine::runtime::prelude::cached_runtime_package_declarations();
                let dependencies: Vec<_> = prelude.iter().chain(host).chain(internal).collect();
                let generated = submilli_engine::codegen::codegen_with_type_info(
                    &source,
                    "lying-guard.ts",
                    FileId(0),
                    &ast,
                    &dependencies,
                )
                .unwrap();
                let compiled = submilli_engine::CompiledScript {
                    wasm: generated.wasm,
                    type_info: generated.type_info,
                    warnings: vec![],
                    timings: Default::default(),
                };
                pollster::block_on(RuntimeConfig::default().run_compiled(&compiled))
            })
            .unwrap()
            .join()
            .unwrap()
        else {
            panic!("{label}: lying predicate must trap at runtime");
        };
        let msg = err.to_string();
        assert!(
            msg.contains("expected") || msg.contains("TypeError") || msg.contains("cast"),
            "{label}: unexpected runtime error: {msg}"
        );
        if label == "box_filter" {
            assert!(
                !msg.contains("expected unknown"),
                "{label}: error should name narrowed type, not unknown: {msg}"
            );
        }
    };

    for (label, call) in [
        (
            "opt_filter",
            "const ys = getArr()?.filter(lie); return String(ys?.length);",
        ),
        (
            "opt_find",
            "const y = getArr()?.find(lie); return String(y);",
        ),
        (
            "opt_findLast",
            "const z = getArr()?.findLast(lie); return String(z);",
        ),
        (
            "box_filter",
            "const ws = getBox()?.xs.filter(lie); return String(ws?.length);",
        ),
    ] {
        let src = format!(
            r#"
            function lie(x: unknown): x is string {{ return typeof x === "string"; }}
            function getArr(): (string | number)[] | undefined {{ return [1, 2]; }}
            function getBox(): {{ xs: (string | number)[] }} | undefined {{ return {{ xs: [1, 2] }}; }}
            function main(): string {{
                {call}
            }}
            "#
        );
        assert_traps(label, &src, narrow_chained_predicate_call);
    }

    // Variadic tuple receiver `[string[], ...string[]]` (as an alternate front
    // end emits) has element union `string[] | string`, so narrowing to
    // `string[][]` must validate elements (rather than confusing `...string[]`'s
    // array type with an element of type `string[]`).
    let variadic_tuple_src = r#"
        function lieArr(x: unknown): x is string[] { return false; }
        function getTuple(): (string[] | string)[] | undefined { return [["ok"], "not-an-array"]; }
        function main(): string {
            const ys = getTuple()?.filter(lieArr);
            return String(ys?.length);
        }
    "#;
    assert_traps("variadic_tuple_opt_filter", variadic_tuple_src, |ast| {
        narrow_chained_predicate_call(ast);
        let variadic_tuple = Type::Tuple(submilli_engine::TupleType {
            elements: vec![Type::Array(Box::new(Type::String))],
            optional: 0,
            variadic: Some(submilli_engine::Variadic {
                at: 1,
                ty: Box::new(Type::Array(Box::new(Type::String))),
            }),
        });
        let variadic_opt = Type::union(vec![variadic_tuple, Type::Undefined]);
        let mut rewritten = 0usize;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr_mut(id).unwrap();
            if matches!(
                &expr.kind,
                TypedExprKind::Call { mangled, .. } if mangled.as_str() == "main#getTuple"
            ) {
                expr.ty = variadic_opt.clone();
                rewritten += 1;
            }
        }
        assert_eq!(rewritten, 1);
    });

    // Plain non-predicate `filter` over a variadic tuple `[Box, ...Box[]]`
    // computes element union `Box` (not `Box | Box[]`), so it compiles cleanly
    // without spuriously forcing a predicate return check.
    let plain_variadic_src = r#"
        type Box = { unusedField: number };
        function main(): string {
            const xs: Box[] = [{ unusedField: 1 }, { unusedField: 2 }];
            const ys: Box[] = xs.filter(() => true);
            return String(ys.length);
        }
    "#;
    assert_eq!(
        run(plain_variadic_src, |ast| {
            let mut box_ty = None;
            for id in ast.expr_ids().unwrap() {
                if let Type::Array(elem) = &ast.try_expr(id).unwrap().ty
                    && matches!(elem.peel(), Type::Object { fields, .. } if fields.contains_key("unusedField"))
                {
                    box_ty = Some((**elem).clone());
                    break;
                }
            }
            let box_ty = box_ty.expect("Box element type");
            let variadic_tuple = Type::Tuple(submilli_engine::TupleType {
                elements: vec![box_ty.clone()],
                optional: 0,
                variadic: Some(submilli_engine::Variadic {
                    at: 1,
                    ty: Box::new(Type::Array(Box::new(box_ty))),
                }),
            });
            let mut rewritten = 0usize;
            for id in ast.expr_ids().unwrap() {
                if let TypedExprKind::MethodCall {
                    receiver,
                    iface,
                    member,
                    ..
                }
                | TypedExprKind::GenericMethodCall {
                    receiver,
                    iface,
                    member,
                    ..
                } = &ast.try_expr(id).unwrap().kind
                    && *iface == submilli_engine::mangle::prelude("Array")
                    && member.key().is_named("filter")
                {
                    let receiver = *receiver;
                    ast.try_expr_mut(receiver).unwrap().ty = variadic_tuple.clone();
                    rewritten += 1;
                }
            }
            assert_eq!(rewritten, 1);
        }),
        "2"
    );

    // Optional-chain predicate narrowing to recursive aliases and objects with
    // template-literal fields must still prepare field names, accessor signatures,
    // and recursive validators in codegen analysis/discovery.
    let recursive_node_src = r#"
        type Node = { next?: Node; tag: `n_${string}` };
        function lieNode(x: unknown): x is Node { return false; }
        function getArr(): (string | Node)[] | undefined { return ["not-a-node"]; }
        function main(): string {
            const ns = getArr()?.filter(lieNode);
            return String(ns?.length);
        }
    "#;
    assert_traps(
        "opt_filter_recursive_node",
        recursive_node_src,
        narrow_chained_predicate_call,
    );

    let tagged_decoy_src = r#"
        type Tagged = { value: number; tag: `a${string}` };
        function lieTagged(x: unknown): x is Tagged { return false; }
        function getArr(): (string | Tagged)[] | undefined { return ["not-tagged"]; }
        function main(): string {
            const decoy = { "get value": 1 };
            const ys = getArr()?.filter(lieTagged);
            return String(decoy["get value"]) + ":" + String(ys?.length);
        }
    "#;
    assert_traps(
        "opt_filter_tagged_decoy",
        tagged_decoy_src,
        narrow_chained_predicate_call,
    );

    // Enum target must validate enum member values via `record_runtime_type_test`,
    // not merely check that the value is a string.
    let enum_src = r#"
        enum Color { Red = "r", Blue = "b" }
        function lieColor(x: unknown): x is Color { return x === Color.Red || x === Color.Blue; }
        function main(): string {
            const xs: (Color | string)[] = ["not-a-color"];
            const cs = xs.filter(lieColor);
            return String(cs.length);
        }
    "#;
    assert_traps("enum_filter", enum_src, |_| {});

    // Alternate front end emitting an unwrapped `GenericMethodCall` for `filter`
    // (without Submilli's outer `TypedExprKind::Cast`), including object and
    // recursive-alias targets whose shapes have no `TypedExprKind::Cast` entry.
    let unwrap_array_predicate = |ast: &mut TypedAst| {
        let mut unwrapped = 0usize;
        for id in ast.expr_ids().unwrap() {
            let expr = ast.try_expr(id).unwrap().clone();
            if let TypedExprKind::Cast {
                value, target_ty, ..
            } = expr.kind
            {
                let inner = ast.try_expr(value).unwrap().clone();
                if matches!(
                    &inner.kind,
                    TypedExprKind::MethodCall { iface, member, .. }
                    | TypedExprKind::GenericMethodCall { iface, member, .. }
                        if *iface == submilli_engine::mangle::prelude("Array")
                            && matches!(
                                member.key(),
                                submilli_engine::MemberKey::Named("filter" | "find" | "findLast")
                            )
                ) {
                    let node = ast.try_expr_mut(id).unwrap();
                    node.kind = inner.kind;
                    node.ty = target_ty;
                    unwrapped += 1;
                }
            }
        }
        assert_eq!(unwrapped, 1);
    };

    let unwrapped_src = r#"
        function lie(x: unknown): x is string { return typeof x === "string"; }
        function main(): string {
            const xs: (string | number)[] = [1, 2];
            const ys = xs.filter(lie);
            return String(ys.length);
        }
    "#;
    assert_traps("unwrapped_filter", unwrapped_src, unwrap_array_predicate);

    let unwrapped_find_src = r#"
        function lie(x: unknown): x is string { return typeof x === "string"; }
        function main(): string {
            const xs: (string | number)[] = [1, 2];
            const y = xs.find(lie);
            return String(y);
        }
    "#;
    assert_traps("unwrapped_find", unwrapped_find_src, unwrap_array_predicate);

    let unwrapped_find_last_src = r#"
        function lie(x: unknown): x is string { return typeof x === "string"; }
        function main(): string {
            const xs: (string | number)[] = [1, 2];
            const z = xs.findLast(lie);
            return String(z);
        }
    "#;
    assert_traps(
        "unwrapped_find_last",
        unwrapped_find_last_src,
        unwrap_array_predicate,
    );

    let unwrapped_wide_receiver_src = r#"
        function lie(x: unknown): x is string { return typeof x === "string"; }
        function main(): string {
            const box: { xs: (string | number)[] } = { xs: [1, 2] };
            const ys = box.xs.filter(lie);
            return String(ys.length);
        }
    "#;
    assert_traps(
        "unwrapped_wide_receiver_filter",
        unwrapped_wide_receiver_src,
        unwrap_array_predicate,
    );

    let unwrapped_obj_src = r#"
        type GuardOnly = { onlyInGuard: number };
        function lieObj(x: unknown): x is GuardOnly { return false; }
        function main(): string {
            const xs: (string | GuardOnly)[] = ["nope"];
            const ys = xs.filter(lieObj);
            return String(ys.length);
        }
    "#;
    assert_traps(
        "unwrapped_filter_object",
        unwrapped_obj_src,
        unwrap_array_predicate,
    );

    let unwrapped_recursive_src = r#"
        type Node = { next?: Node; val: number };
        function lieRec(x: unknown): x is Node { return false; }
        function main(): string {
            const xs: (string | Node)[] = ["nope"];
            const ys = xs.filter(lieRec);
            return String(ys.length);
        }
    "#;
    assert_traps(
        "unwrapped_filter_recursive",
        unwrapped_recursive_src,
        unwrap_array_predicate,
    );
}

/// Replaces each `utc(Number, ...fields)` marker call with the call a front end
/// writes for `Date.UTC(...fields)`, and each other `Number` value with `Date`.
fn replace_date_utc_calls(ast: &mut TypedAst) -> usize {
    let prelude = submilli_engine::mangle::prelude;
    let mut replaced = 0;
    for id in ast.expr_ids().unwrap() {
        let expr = ast.try_expr(id).unwrap().clone();
        match expr.kind {
            TypedExprKind::GlobalRef { mangled, mut name } if mangled == prelude("Number") => {
                name.name = "Date".into();
                let expr = ast.try_expr_mut(id).unwrap();
                expr.kind = TypedExprKind::GlobalRef {
                    mangled: prelude("Date"),
                    name,
                };
                expr.ty = Type::prelude_interface("DateConstructor", Vec::new());
            }
            TypedExprKind::Call { mangled, args, .. } if mangled.as_str() == "main#utc" => {
                let TypedExprKind::ArrayLiteral { elements, .. } =
                    ast.try_expr(args[1]).unwrap().kind.clone()
                else {
                    panic!("expected the packed rest array");
                };
                let span = expr.span;
                assert!(
                    ast.rest_packed_calls
                        .remove(&(span.file.0, span.start, span.end))
                );
                ast.try_expr_mut(id).unwrap().kind = TypedExprKind::MethodCall {
                    receiver: args[0],
                    iface: prelude("DateConstructor"),
                    member: submilli_engine::Member::Named(Ident {
                        name: "UTC".into(),
                        span,
                    }),
                    args: elements.iter().map(TypedArrayElement::expr_id).collect(),
                    type_predicate: None,
                    private_name: None,
                };
                replaced += 1;
            }
            _ => {}
        }
    }
    replaced
}

/// The expected values are Node's for the same program.
#[test]
fn date_utc_gives_the_milliseconds_from_the_epoch() {
    // The engine front end rejects `Date`, so `Number` stands for it.
    let source = include_str!("typed_value_sources/date-utc.ts")
        .replace("Date.UTC(", "utc(Number, ")
        .replace("Date", "Number");
    let source = format!(
        "function utc(date: unknown, ...fields: (number | undefined)[]): number {{ return 0; }}
         {source}"
    );
    assert_eq!(
        run(&source, |ast| assert_eq!(replace_date_utc_calls(ast), 38)),
        [
            "1705321800000,1709251199999",
            "1704067200000,1719792000000,0,-86400000",
            "-2208988800000,915148800000,915148800000,-2208988800000",
            "-59011459200000,-62198755200000",
            "1735689600000,1703980800000,1703980800000",
            "1677628800000,1704068971500",
            "1706749261001",
            "8640000000000000,NaN",
            "-8640000000000000,NaN",
            "0,-12681705600000",
            "NaN,NaN,NaN",
            "45184694400000,NaN",
            "31859740800000,NaN",
            "Infinity",
            "NaN,NaN,NaN",
            "NaN,NaN",
            "1704153600000",
            "year,month,date",
            "function:function Date() { [native code] }:true",
            "7,1706745600000,NaN",
        ]
        .join("|")
    );
}

/// SUB-2690: a front end may write the `undefined` a read found no value for
/// as the initializer of a maybe-missing local, and list it in
/// `widened_missing_reads`. The local is then missing, so a use at `T` throws
/// where a check takes `undefined`. An initializer it doesn't list is a value
/// that is there, even an `undefined` one.
#[test]
fn a_written_missing_value_leaves_its_local_missing() {
    // The engine's front end can't write the initializer, so each `vs[i]`
    // stands for it.
    let source = r#"
        function use<T extends string | undefined>(vs: T[], i: number): T {
            const held = vs[i];
            return held;
        }
        function copy<T extends string | undefined>(vs: T[], i: number): T {
            const held = vs[i];
            const other = held;
            return other;
        }
        function check<T extends string>(vs: T[], i: number): string {
            const held = vs[i];
            return held === undefined ? "missing" : held;
        }
        function outcome(read: () => string | undefined): string {
            try {
                return String(read());
            } catch (e) {
                return e.name;
            }
        }
        function main(): string {
            return [
                outcome(() => use<string | undefined>(["a"], 0)),
                outcome(() => copy<string | undefined>(["a"], 0)),
                check(["a"], 0),
            ].join("|");
        }
    "#;
    let write_undefined = |ast: &mut TypedAst, listed: bool| {
        let mut count = 0;
        for stmt in ast.stmt_ids().unwrap() {
            let TypedStmtKind::Const { name, value, .. } = ast.try_stmt(stmt).unwrap().kind.clone()
            else {
                continue;
            };
            if name.name != "held" {
                continue;
            }
            assert!(ast.maybe_missing_locals.contains_key(&name.span));
            let expr = ast.try_expr_mut(value).unwrap();
            assert!(matches!(expr.kind, TypedExprKind::IndexAccess { .. }));
            expr.kind = TypedExprKind::Undefined;
            expr.ty = Type::Undefined;
            if listed {
                ast.widened_missing_reads.insert(value, Type::Undefined);
                assert_eq!(ast.written_type(value).unwrap(), &Type::Undefined);
            } else {
                ast.widened_missing_reads.remove(&value);
            }
            count += 1;
        }
        assert_eq!(count, 3);
    };
    assert_eq!(run(source, |_| {}), "a|a|a");
    assert_eq!(
        run(source, move |ast| write_undefined(ast, true)),
        "MissingValueError|MissingValueError|missing"
    );
    assert_eq!(
        run(source, move |ast| write_undefined(ast, false)),
        "undefined|undefined|missing"
    );
}

/// SUB-2873: a front end may list an operator's value in
/// `widened_missing_reads` when one of its parts is a read that may find no
/// value. The part that gives the value then decides whether the local is
/// missing: a read that finds an `undefined` leaves it present.
#[test]
fn a_part_that_gives_a_held_value_decides_whether_it_is_missing() {
    // The engine's front end holds only a plain read maybe missing, so each
    // `held…` local is made one that holds its operator's value.
    let source = r#"
        function branch<T>(vs: T[], i: number): T {
            const held = i < 1 ? vs[0] : i < 2 ? vs[1] : vs[2];
            return held;
        }
        function coalesced<T>(vs: T[], s: string | null): T | string {
            const held = s ?? vs[0];
            return held;
        }
        function either<T>(vs: T[], s: string): T | string {
            const held = s || vs[0];
            return held;
        }
        function both<T>(vs: T[], on: boolean): T | boolean {
            const held = on && vs[0];
            return held;
        }
        function leftOfAnd<T>(vs: T[]): T | string {
            const held = vs[0] && "right";
            return held;
        }
        function nested<T>(vs: T[], on: boolean): T | string | boolean {
            const held = on && ((on ? null : "text") ?? vs[0]);
            return held;
        }
        function comma<T>(vs: T[]): T {
            const held_comma = vs[0];
            return held_comma;
        }
        function sequence<T>(vs: T[]): T {
            const held_sequence = vs[0];
            return held_sequence;
        }
        function cast<T>(vs: T[]): T {
            const held_cast = vs[0];
            return held_cast;
        }
        function outcome(read: () => unknown): string {
            try {
                return String(read());
            } catch (e) {
                return e.name === "MissingValueError" ? "missing" : e.name;
            }
        }
        type N = number | undefined;
        function main(): string {
            const found: N[] = [undefined, 2];
            const none: N[] = [];
            return [
                [0, 1, 2].map((i) => outcome(() => branch<N>(found, i))).join(),
                [found, none].map((vs) => outcome(() => coalesced<N>(vs, null))).join(),
                outcome(() => coalesced<N>(none, "left")),
                [found, none].map((vs) => outcome(() => either<N>(vs, ""))).join(),
                outcome(() => either<N>(none, "left")),
                [found, none].map((vs) => outcome(() => both<N>(vs, true))).join(),
                outcome(() => both<N>(none, false)),
                [found, none, [1]].map((vs) => outcome(() => leftOfAnd<N>(vs))).join(),
                [found, none].map((vs) => outcome(() => nested<N>(vs, true))).join(),
                [found, none].map((vs) => outcome(() => comma<N>(vs))).join(),
                [found, none].map((vs) => outcome(() => sequence<N>(vs))).join(),
                [found, none].map((vs) => outcome(() => cast<N>(vs))).join(),
            ].join("|");
        }
    "#;
    assert_eq!(
        run(source, |ast| assert_eq!(hold_operator_values(ast), 9)),
        [
            "undefined,2,missing",
            "undefined,missing",
            "left",
            "undefined,missing",
            "left",
            "undefined,missing",
            "false",
            "undefined,missing,right",
            "undefined,missing",
            "undefined,missing",
            "undefined,missing",
            "undefined,missing",
        ]
        .join("|")
    );
}

/// Makes each `const` named `held…` a local that holds a maybe-missing value,
/// and lists its value with the parts that may be missing. The rest of its name
/// is the node that [`wrap_held_value`] wraps the value in, for the kinds no
/// source form of this front end gives. Returns how many it changed.
fn hold_operator_values(ast: &mut TypedAst) -> usize {
    let mut held = Vec::new();
    for stmt in ast.stmt_ids().unwrap() {
        if let TypedStmtKind::Const {
            name, ty, value, ..
        } = &mut ast.try_stmt_mut(stmt).unwrap().kind
            && name.name.starts_with("held")
        {
            if !ty.holds_undefined() {
                *ty = Type::union(vec![ty.clone(), Type::Undefined]);
            }
            held.push((name.clone(), *value));
        }
    }
    for (name, value) in &held {
        ast.maybe_missing_locals.insert(
            name.span,
            submilli_front_end::typed_ast::MaybeMissingLocal {
                message: format!("`{}` is missing", name.name),
                has_present_flag: true,
            },
        );
        ast.widened_bindings.insert(name.span);
        list_missing_parts(ast, *value);
        wrap_held_value(ast, &name.name, *value);
    }
    held.len()
}

/// Lists `id`, and the parts its value comes from, when it may be missing.
fn list_missing_parts(ast: &mut TypedAst, id: submilli_engine::ExprId) {
    let parts = match ast.try_expr(id).unwrap().kind.clone() {
        TypedExprKind::IndexAccess { .. } => vec![],
        TypedExprKind::Ternary { then_, else_, .. } => vec![then_, else_],
        TypedExprKind::NullishCoalesce { rhs, .. }
        | TypedExprKind::Binary {
            op: BinOp::Or, rhs, ..
        } => vec![rhs],
        TypedExprKind::Binary {
            op: BinOp::And,
            lhs,
            rhs,
        } => vec![lhs, rhs],
        _ => return,
    };
    for part in parts {
        list_missing_parts(ast, part);
    }
    let expr = ast.try_expr_mut(id).unwrap();
    let written = expr.ty.clone();
    if !written.holds_undefined() {
        expr.ty = Type::union(vec![written.clone(), Type::Undefined]);
    }
    ast.widened_missing_reads.entry(id).or_insert(written);
}

/// Puts the listed read `id` inside the wrapper that `name` asks for.
fn wrap_held_value(ast: &mut TypedAst, name: &str, id: submilli_engine::ExprId) {
    if name == "held" {
        return;
    }
    let read = ast.try_expr(id).unwrap().clone();
    let (ty, span) = (read.ty.clone(), read.span);
    let inner = ast.try_push_expr(read).unwrap();
    let written = ast.widened_missing_reads[&id].clone();
    ast.widened_missing_reads.insert(inner, written);
    let kind = match name {
        "held_comma" => TypedExprKind::EffectThen {
            effect: ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::Number(0.0),
                    ty: Type::Number,
                    span,
                })
                .unwrap(),
            result: inner,
        },
        "held_sequence" => TypedExprKind::Sequence {
            stmts: vec![],
            result: inner,
        },
        "held_cast" => TypedExprKind::Cast {
            value: inner,
            target_ty: ty,
            check: None,
        },
        _ => panic!("no wrapper for `{name}`"),
    };
    ast.try_expr_mut(id).unwrap().kind = kind;
}

/// SUB-1828: a front end that follows TypeScript places a function of fixed
/// parameters, or one of another number of them before its rest parameter, at a
/// function type with a rest parameter. A call through that type passes each
/// packed argument on by itself.
#[test]
fn a_function_at_a_rest_type_takes_the_packed_arguments_one_by_one() {
    // The engine's front end refuses these, so each is written as a cast
    // through `unknown` that is then taken out.
    let source = r#"
        type Rest = (m: string, ...args: unknown[]) => string;
        type AllRest = (...args: string[]) => string;
        type Notify = (m: string, ...args: unknown[]) => void;
        type Generic = <T>(m: T, ...args: T[]) => T;
        interface Holder { run: Rest; }
        function show(...xs: unknown[]): string {
            return xs.map((x) => String(x)).join(",");
        }
        const none = (): string => "none";
        const same = (m: string, a: unknown): string => show(m, a);
        const more = (m: string, a: unknown, b: unknown): string => show(m, a, b);
        const filled = (m: string, a: unknown = "d"): string => show(m, a);
        const rest = (m: string, a: unknown, ...xs: unknown[]): string => `${show(m, a)}[${show(...xs)}]`;
        const all = (...xs: unknown[]): string => `[${show(...xs)}]`;
        const two = (a: string, b: string): string => show(a, b);
        function declared(m: string, a: unknown): string { return show("declared", m, a); }
        function call(f: Rest): string {
            return [f("m"), f("m", 1), f("m", 1, 2, 3)].join(" ");
        }
        function spread(f: Rest, xs: unknown[]): string { return f("m", ...xs); }
        class Runner {
            held: Rest;
            constructor(f: Rest) { this.held = f; }
            run(): string { return this.held("m", 1, 2); }
            give(): Rest { return this.held; }
        }
        function pick<T>(m: T, a: T): T { return a; }
        function main(): string {
            const seen: string[] = [];
            const note = (m: string, a: unknown): void => { seen.push(show(m, a)); };
            const notify: Notify = note as unknown as Notify;
            notify("n", 1, 2);
            const held: Rest = same as unknown as Rest;
            const joined: AllRest = two as unknown as AllRest;
            const list: Rest[] = [more as unknown as Rest, none as unknown as Rest];
            const holder: Holder = { run: rest as unknown as Rest };
            const erased: unknown = held;
            const fixedAgain = erased as (m: string, a: unknown) => string;
            const restAgain = erased as Rest;
            const generic: Generic = pick as unknown as Generic;
            return [
                call(none as unknown as Rest),
                call(same as unknown as Rest),
                call(more as unknown as Rest),
                call(filled as unknown as Rest),
                call(rest as unknown as Rest),
                call(all as unknown as Rest),
                call(declared as unknown as Rest),
                joined("a", "b", "c"),
                spread(more as unknown as Rest, [1, 2, 3]),
                seen.join(),
                held("m", 1, 2),
                list.map((f) => f("m", 1, 2)).join(" "),
                holder.run("m", 1, 2, 3),
                new Runner(same as unknown as Rest).run(),
                new Runner(same as unknown as Rest).give()("m", 4, 5),
                fixedAgain("m", 1),
                restAgain("m", 1, 2),
                generic<string>("x", "y", "z"),
                `${held.length} ${held === (same as unknown as Rest)}`,
            ].join("|");
        }
    "#;
    assert_eq!(
        run(source, |ast| assert_eq!(
            drop_casts_through_unknown(ast),
            18
        )),
        [
            "none none none",
            "m,undefined m,1 m,1",
            "m,undefined,undefined m,1,undefined m,1,2",
            "m,d m,1 m,1",
            "m,undefined[] m,1[] m,1[2,3]",
            "[m] [m,1] [m,1,2,3]",
            "declared,m,undefined declared,m,1 declared,m,1",
            "a,b",
            "m,1,2",
            "n,1",
            "m,1",
            "m,1,2 none",
            "m,1[2,3]",
            "m,1",
            "m,4",
            "m,1",
            "m,1",
            "y",
            "2 true",
        ]
        .join("|")
    );
}

/// Replaces each `value as unknown as T` with `value`, which then flows into a
/// `T` unchecked. Returns how many it replaced.
fn drop_casts_through_unknown(ast: &mut TypedAst) -> usize {
    let mut dropped = Vec::new();
    for id in ast.expr_ids().unwrap() {
        if let TypedExprKind::Cast { value, .. } = ast.try_expr(id).unwrap().kind
            && let TypedExprKind::Cast {
                value: inner,
                target_ty: Type::Unknown,
                ..
            } = ast.try_expr(value).unwrap().kind
        {
            dropped.push((id, inner));
        }
    }
    for &(id, inner) in &dropped {
        *ast.try_expr_mut(id).unwrap() = ast.try_expr(inner).unwrap().clone();
    }
    dropped.len()
}

/// Give each `const` named `held…` the name of a front end's temporary, and
/// every read of it, plain or narrowed. Returns how many it renamed.
fn hold_in_temporaries(ast: &mut TypedAst) -> usize {
    fn hidden(name: &str) -> Option<String> {
        name.strip_prefix("held")
            .map(|rest| format!("#chain_{rest}"))
    }
    fn rename_root(path: &mut submilli_front_end::narrowing::ReferencePath) {
        if let submilli_front_end::narrowing::BindingId::Local { name, .. } = &mut path.root
            && let Some(renamed) = hidden(name)
        {
            *name = renamed;
        }
    }
    let mut renamed = 0;
    for id in ast.stmt_ids().unwrap() {
        match &mut ast.try_stmt_mut(id).unwrap().kind {
            TypedStmtKind::Const { name, .. } => {
                if let Some(temporary) = hidden(&name.name) {
                    name.name = temporary;
                    renamed += 1;
                }
            }
            TypedStmtKind::NarrowRegion { path, .. } => rename_root(path),
            _ => {}
        }
    }
    for id in ast.expr_ids().unwrap() {
        match &mut ast.try_expr_mut(id).unwrap().kind {
            TypedExprKind::LocalRef { ident, .. } => {
                if let Some(temporary) = hidden(&ident.name) {
                    ident.name = temporary;
                }
            }
            TypedExprKind::LocalNarrowRef { path, .. } | TypedExprKind::Narrowed { path, .. } => {
                rename_root(path);
            }
            _ => {}
        }
    }
    renamed
}

/// ts-rust reads `b.maybe?.[4]` through a temporary, so a getter runs once. The
/// error of a read that finds no value names what the temporary holds.
#[test]
fn an_index_read_names_the_value_a_temporary_holds() {
    let source = r#"
        interface Box { maybe?: number[]; inner: { maybe?: number[] }; }
        function outcome(read: () => string): string {
            try { return read(); } catch (e) { return e instanceof Error ? e.message : "?"; }
        }
        function member(b: Box): string {
            const held0 = b.maybe;
            return held0 === undefined ? "u" : held0[4].toFixed(0);
        }
        function nested(b: Box): string {
            const held1 = b.inner;
            return held1.maybe === undefined ? "u" : held1.maybe[4].toFixed(0);
        }
        function twice(b: Box): string {
            const held2 = b.inner;
            const held3 = held2.maybe;
            return held3 === undefined ? "u" : held3[4].toFixed(0);
        }
        function called(b: Box): string {
            const held4 = [b.inner][0].maybe;
            return held4 === undefined ? "u" : held4[4].toFixed(0);
        }
        function shared(b: Box): string {
            const held5 = b.maybe;
            return held5 === undefined ? "u" : held5[4].toFixed(0);
        }
        function sharedToo(b: Box): string {
            const held5 = b.inner.maybe;
            return held5 === undefined ? "u" : held5[4].toFixed(0);
        }
        function main(): string {
            const b: Box = { maybe: [1], inner: { maybe: [1] } };
            return [member, nested, twice, called, shared, sharedToo]
                .map((read) => outcome(() => read(b)))
                .join("\n");
        }
    "#;
    let named = |name: &str| {
        format!(
            "index 4 is out of range for `{name}` (length 1); \
             use `{name}[4] ?? …` or `{name}.at(4)`"
        )
    };
    let output = run(source, |ast| assert_eq!(hold_in_temporaries(ast), 7));
    let messages: Vec<&str> = output.lines().collect();
    assert_eq!(messages.len(), 6, "{output}");
    assert_eq!(messages[0], named("b.maybe"));
    assert_eq!(messages[1], named("b.inner.maybe"));
    assert_eq!(messages[2], named("b.inner.maybe"));
    // No source name says what these hold: an element of a literal, and two
    // temporaries of one name.
    for message in &messages[3..] {
        assert!(
            message.starts_with("index 4 is out of range") && !message.contains('#'),
            "{message}"
        );
        assert!(!message.contains(" for "), "{message}");
    }
}

/// `T & unknown[]`, as TypeScript writes a generic narrowed by `Array.isArray`,
/// for the engine front end's refined `T`.
fn written_as_an_intersection(ty: &Type) -> Type {
    match ty {
        Type::Refined { ty, .. } => {
            Type::Intersection(vec![Type::TypeVar("T".into()), ty.as_ref().clone()])
        }
        Type::Union(members) => {
            Type::Union(members.iter().map(written_as_an_intersection).collect())
        }
        _ => ty.clone(),
    }
}

/// An intersection's value is held as `T`'s, so its methods convert it to an
/// array, bytes or a number first.
#[test]
fn calls_methods_on_a_narrowed_generic() {
    let source = include_str!("typed_value_sources/narrowed-generic-methods.ts");
    assert_eq!(
        run(source, |ast| {
            let mut retyped = 0;
            for id in ast.expr_ids().unwrap() {
                let expr = ast.try_expr_mut(id).unwrap();
                let ty = written_as_an_intersection(&expr.ty);
                retyped += usize::from(ty != expr.ty);
                expr.ty = ty;
                if let TypedExprKind::Narrowed { cast_info, .. } = &mut expr.kind {
                    cast_info.to_ty = written_as_an_intersection(&cast_info.to_ty);
                }
            }
            for id in ast.stmt_ids().unwrap() {
                match &mut ast.try_stmt_mut(id).unwrap().kind {
                    TypedStmtKind::Let { ty, .. } => *ty = written_as_an_intersection(ty),
                    TypedStmtKind::NarrowRegion { cast_info, .. } => {
                        cast_info.to_ty = written_as_an_intersection(&cast_info.to_ty);
                    }
                    _ => {}
                }
            }
            assert_eq!(retyped, 15);
        }),
        "2|1-2,1,2|222|undefinedundefinedundefined|3|1,1|2.0"
    );
}
