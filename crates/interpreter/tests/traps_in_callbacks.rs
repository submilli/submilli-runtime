//! A trap ends the run wherever the program reaches it. Under a host function
//! that re-entered guest code it behaves as it does without the callback: a
//! surrounding `try`/`catch` must not see it.

use std::time::Duration;

use submilli_engine::{compile_script, runtime::RuntimeConfig};
use wasmtime::{Trap, WasmBacktrace};

/// Every program below returns normally from its handler, so a run that reaches
/// one is an `Ok`.
fn run(raise: &str, body: &str, cfg: RuntimeConfig) -> wasmtime::Result<()> {
    let source =
        format!("{PRELUDE}\nfunction main(): string {{\n{body}\n}}\n").replace("RAISE", raise);
    let compiled = compile_script(&source, "test.ts", submilli_engine::FileId(0), &[], &[])
        .map_err(|diagnostics| wasmtime::Error::msg(format!("compile failed: {diagnostics:#?}")))?;
    // Re-entry nests interpreter frames on the native stack, so the thread is
    // sized for the config as the CLI and the server size theirs.
    let thread = std::thread::Builder::new()
        .stack_size(cfg.native_stack_size())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(wasmtime::Error::new)?;
            runtime.block_on(cfg.run_compiled(&compiled)).map(|_| ())
        })
        .map_err(wasmtime::Error::new)?;
    thread
        .join()
        .map_err(|_| wasmtime::Error::msg("the run panicked"))?
}

const PRELUDE: &str = r#"
function recurse(depth: number): number { return recurse(depth + 1) + 1; }
function spin(): number { let n = 0; while (true) { n = n + 1; } }
class EntryKey {
  toString(): string { throw new Error("entry failed"); }
}
class RaisingDestination {
  set value(value: number) { RAISE; }
}
class ViaToJson {
  // The `if` keeps the `return` reachable when RAISE is a `throw`.
  toJson(): string { if (true) { RAISE; } return "{}"; }
}
// Wrapping `ViaToJson` forces `JSON.stringify` through the host
// `ObjectConstructor#toJson` serializer before re-entering guest `toJson`.
class JsonHolder {
  item: ViaToJson = new ViaToJson();
}
"#;

/// The ways a program hands a closure, setter, or serializer hook to a host
/// function, each wrapped in a `try`/`catch` whose handler returns normally.
/// `RAISE` stands for the call that reaches the limit, here and in the prelude.
const CALLBACK_SITES: &[(&str, &str)] = &[
    (
        "direct call",
        r#"try { RAISE; } catch (e) { return "caught"; } return "done";"#,
    ),
    (
        "Array.forEach",
        r#"try { [1].forEach((x: number) => { RAISE; }); } catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Array.map",
        r#"try { [1].map((x: number): number => RAISE); } catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Array.filter",
        r#"try { [1].filter((x: number): boolean => RAISE > 0); } catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Array.sort",
        r#"try { [2, 1].sort((a: number, b: number): number => RAISE); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Map.forEach",
        r#"const entries = new Map<string, number>();
           entries.set("a", 1);
           try { entries.forEach((value: number, key: string) => { RAISE; }); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Set.forEach",
        r#"const members = new Set<number>();
           members.add(1);
           try { members.forEach((value: number) => { RAISE; }); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Object.fromEntries close",
        r#"const pair: [string, number] = ["key", 1];
           const erased: unknown[] = pair;
           erased[0] = new EntryKey();
           const iterable: Iterable<[string, number]> = {
             iterator: (): Iterator<[string, number]> => ({
               next: (): IteratorResult<[string, number]> => ({ done: false, value: pair }),
               close: (): void => { RAISE; },
             }),
           };
           try { Object.fromEntries(iterable); } catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Object.assign setter",
        r#"try { Object.assign(new RaisingDestination(), { value: 1 }); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Object.groupBy callback",
        r#"try { Object.groupBy([1], (value: number): number => RAISE); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "Object.groupBy close",
        r#"const iterable: Iterable<number> = {
             iterator: (): Iterator<number> => ({
               next: (): IteratorResult<number> => ({ done: false, value: 1 }),
               close: (): void => { RAISE; },
             }),
           };
           try { Object.groupBy(iterable, (): EntryKey => new EntryKey()); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "a callback under a callback",
        r#"try { [1].forEach((x: number) => { [1].map((y: number): number => RAISE); }); }
           catch (e) { return "caught"; }
           return "done";"#,
    ),
    (
        "a toJson override under JSON.stringify",
        r#"try { return JSON.stringify(new JsonHolder()); } catch (e) { return "caught"; }"#,
    ),
    (
        "a finally around the callback",
        r#"try { [1].forEach((x: number) => { RAISE; }); } finally { return "cleaned up"; }"#,
    ),
    (
        "a handler inside the callback",
        r#"[1].forEach((x: number) => { try { RAISE; } catch (e) { } });
           return "done";"#,
    ),
];

fn assert_trap_ends_the_run(raise: &str, cfg: &RuntimeConfig, expected: Trap) {
    for (name, body) in CALLBACK_SITES {
        let err = run(raise, body, cfg.clone()).expect_err(&format!(
            "{name}: the run should end, not continue in the handler"
        ));
        assert_eq!(
            err.downcast_ref::<Trap>(),
            Some(&expected),
            "{name}: expected {expected:?}, got: {err:#}"
        );
        if expected == Trap::OutOfFuel {
            // A small budget must reach the callback, rather than expire in setup.
            let backtrace = err.downcast_ref::<WasmBacktrace>().expect("trap backtrace");
            assert!(
                backtrace.frames().iter().any(|frame| {
                    frame
                        .symbols()
                        .iter()
                        .any(|symbol| symbol.name() == Some("spin"))
                }),
                "{name}: fuel must run out in spin, got: {err:#}"
            );
        }
    }
}

#[test]
fn stack_exhaustion_under_a_callback_is_catchable_as_range_error() {
    // Exercise all 15 callback sites with a compact stack so debug runs stay
    // fast, then verify the default budget on a callback site too.
    let compact = RuntimeConfig {
        max_wasm_stack: 256 * 1024,
        ..RuntimeConfig::default()
    };
    for (name, body) in CALLBACK_SITES {
        let result = run("recurse(0)", body, compact.clone());
        assert!(
            result.is_ok(),
            "{name}: deep recursion should throw a catchable RangeError, got: {result:#?}"
        );
    }
    let body = r#"
        try { [1].map((x: number): number => recurse(x)); }
        catch (e: RangeError) {
            if (e.message !== "Maximum call stack size exceeded") {
                throw new Error("unexpected message: " + e.message);
            }
            return "caught";
        }
        throw new Error("RangeError was not caught");
    "#;
    run("recurse(0)", body, RuntimeConfig::default())
        .expect("catch (e: RangeError) should catch stack overflow from callback");
}

#[test]
fn fuel_exhaustion_under_a_callback_is_not_catchable() {
    let cfg = RuntimeConfig {
        fuel: 20_000,
        ..RuntimeConfig::default()
    };
    assert_trap_ends_the_run("spin()", &cfg, Trap::OutOfFuel);
}

#[test]
fn a_timeout_under_a_callback_is_not_catchable() {
    // Fuel is unbounded so the deadline, not fuel, is what the loop reaches.
    let cfg = RuntimeConfig {
        fuel: u64::MAX,
        timeout: Some(Duration::from_millis(50)),
        ..RuntimeConfig::default()
    };
    assert_trap_ends_the_run("spin()", &cfg, Trap::Interrupt);
}

/// Top-level statements run while the module is instantiated, which the
/// one-shot runner has to bound as it bounds `main`.
#[test]
fn a_timeout_in_top_level_statements_ends_the_run() {
    let source = "let spins = 0;\nwhile (true) { spins = spins + 1; }\nfunction main(): void { }\n";
    let compiled = compile_script(source, "test.ts", submilli_engine::FileId(0), &[], &[])
        .unwrap_or_else(|diagnostics| panic!("compile failed: {diagnostics:#?}"));
    let cfg = RuntimeConfig {
        fuel: u64::MAX,
        timeout: Some(Duration::from_millis(50)),
        ..RuntimeConfig::default()
    };
    let err = pollster::block_on(cfg.run_compiled(&compiled))
        .expect_err("the top-level loop should be interrupted");
    assert_eq!(
        err.downcast_ref::<Trap>(),
        Some(&Trap::Interrupt),
        "{err:#}"
    );
}

#[test]
fn ordinary_errors_under_a_callback_are_still_catchable() {
    let raised_in_the_callback = [
        r#"throw new Error("from the callback")"#,
        // A host function's own failure, as opposed to a trap it passes on.
        r#""x".repeat(-1)"#,
        r#"JSON.parse("{")"#,
    ];
    for raise in raised_in_the_callback {
        let body = r#"
            try { [1].forEach((x: number) => { RAISE; }); }
            catch (e) { return "caught"; }
            throw new Error("the handler did not run");"#;
        run(raise, body, RuntimeConfig::default())
            .unwrap_or_else(|err| panic!("`{raise}` should be caught, got: {err:#}"));
    }
}
