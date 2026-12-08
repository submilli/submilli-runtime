//! Run in a child process so a native stack overflow is reported as a failure.
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use submilli_engine::runtime::RuntimeConfig;
use submilli_engine::{FileId, compile_script, compiler_limits::COMPILER_STACK_BYTES};

const CHILD: &str = "SUBMILLI_NATIVE_STACK_TEST_CHILD";
const CAUGHT_SOURCE: &str = r#"
function depth(n: number): number {
    if (n === 0) { return 0; }
    return [n].map((x: number): number => depth(x - 1))[0] + 1;
}
function main(): number {
    try {
        return depth(200000);
    } catch (e) {
        if (e instanceof RangeError && e.message === "Maximum call stack size exceeded") {
            return -1;
        }
        return -2;
    }
}
"#;
const UNCAUGHT_SOURCE: &str = r#"
function depth(n: number): number {
    if (n === 0) { return 0; }
    return [n].map((x: number): number => depth(x - 1))[0] + 1;
}
function main(): number {
    return depth(200000);
}
"#;

#[test]
fn callback_recursion_throws_range_error_on_documented_stacks() {
    if std::env::var_os(CHILD).is_some() {
        exercise_runners();
        return;
    }
    let mut child = Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "callback_recursion_throws_range_error_on_documented_stacks",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start stack test subprocess");
    let deadline = Instant::now() + Duration::from_secs(120);
    while child.try_wait().expect("poll child").is_none() {
        if Instant::now() >= deadline {
            child.kill().expect("stop timed out child");
            child.wait().expect("reap timed out child");
            panic!("stack test exceeded 120 seconds");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().expect("read child output");
    assert!(
        output.status.success(),
        "stack test exited {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn exercise_runners() {
    let (caught, uncaught, structural) = std::thread::Builder::new()
        .stack_size(COMPILER_STACK_BYTES)
        .spawn(|| {
            let caught = compile_script(CAUGHT_SOURCE, "reentry_caught.ts", FileId(0), &[], &[])
                .expect("compile caught recursive callbacks");
            let uncaught =
                compile_script(UNCAUGHT_SOURCE, "reentry_uncaught.ts", FileId(0), &[], &[])
                    .expect("compile uncaught recursive callbacks");
            let structural = compile_script(
                include_str!("fixtures/cyclic_graph_host_walk.ts"),
                "structural.ts",
                FileId(0),
                &[],
                &[],
            )
            .expect("compile bounded structural walks");
            (caught, uncaught, structural)
        })
        .expect("compiler thread")
        .join()
        .expect("compiler did not panic");
    // Cover small, medium, default, and server-maximum budgets.
    for budget in [
        64 * 1024,
        512 * 1024,
        1024 * 1024,
        RuntimeConfig::default().max_wasm_stack,
        16 * 1024 * 1024,
    ] {
        let cfg = RuntimeConfig {
            max_wasm_stack: budget,
            ..RuntimeConfig::default()
        };
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(cfg.native_stack_size())
                .spawn_scoped(scope, || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime");
                    for compiled_runner in [false, true] {
                        let caught_result = runtime.block_on(async {
                            if compiled_runner {
                                cfg.run_compiled(&caught).await
                            } else {
                                cfg.run(&caught.wasm).await
                            }
                        });
                        let run = caught_result.unwrap_or_else(|err| {
                            panic!(
                                "budget={budget}, run_compiled={compiled_runner}: expected catchable RangeError, got: {err:#}"
                            )
                        });
                        assert_eq!(
                            run.value.as_deref(),
                            Some("-1"),
                            "budget={budget}, run_compiled={compiled_runner}"
                        );

                        let uncaught_result = runtime.block_on(async {
                            if compiled_runner {
                                cfg.run_compiled(&uncaught).await
                            } else {
                                cfg.run(&uncaught.wasm).await
                            }
                        });
                        let error = uncaught_result.expect_err("uncaught recursion must fail");
                        assert!(
                            error
                                .to_string()
                                .contains("RangeError: Maximum call stack size exceeded"),
                            "budget={budget}, run_compiled={compiled_runner}: {error:#}"
                        );
                    }
                    // The fixture promises deep walks under the default budget;
                    // they need not fit a deliberately smaller execution budget.
                    if budget == RuntimeConfig::default().max_wasm_stack {
                        runtime
                            .block_on(cfg.run_compiled(&structural))
                            .expect("bounded host walks fit the documented native stack");
                    }
                })
                .expect("execution thread")
                .join()
                .expect("execution did not panic");
        });
    }

    exercise_edge_budgets();
}

fn exercise_edge_budgets() {
    let mut large_locals = String::from("function big(n: number): number {\n  if (n < 0) {\n");
    for i in 0..700 {
        large_locals.push_str(&format!("    const v{i} = n + {i};\n"));
    }
    large_locals.push_str("    return v0 + v699;\n  }\n  return 1 + big(n + 1);\n}\n");
    large_locals.push_str(
        "function main(): string {\n  try {\n    big(0);\n    return \"no-throw\";\n  } catch (e) {\n    return e instanceof RangeError && e.message === \"Maximum call stack size exceeded\" ? \"caught\" : \"other\";\n  }\n}\n",
    );
    let minimal_source = "function main(): number { return 1; }";
    let (large_frame, minimal) = std::thread::Builder::new()
        .stack_size(COMPILER_STACK_BYTES)
        .spawn(move || {
            let large_frame = compile_script(&large_locals, "large_frame.ts", FileId(0), &[], &[])
                .expect("compile large frame");
            let minimal = compile_script(minimal_source, "minimal.ts", FileId(0), &[], &[])
                .expect("compile minimal program");
            (large_frame, minimal)
        })
        .expect("compiler thread")
        .join()
        .expect("compiler did not panic");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let small_cfg = RuntimeConfig {
        max_wasm_stack: 16 * 1024,
        ..RuntimeConfig::default()
    };
    let large_run = runtime
        .block_on(small_cfg.run_compiled(&large_frame))
        .expect("large frame on 16 KiB budget must throw catchable RangeError, not trap");
    assert_eq!(large_run.value.as_deref(), Some("caught"));

    let min_cfg = RuntimeConfig {
        max_wasm_stack: 1024,
        ..RuntimeConfig::default()
    };
    let min_run = runtime
        .block_on(min_cfg.run_compiled(&minimal))
        .expect("minimal value-returning main must run under 1 KiB stack budget");
    assert_eq!(min_run.value.as_deref(), Some("1"));

    #[cfg(not(debug_assertions))]
    {
        let host_1000 = std::thread::Builder::new()
            .stack_size(COMPILER_STACK_BYTES)
            .spawn(|| {
                compile_script(
                    "function depth(n: number): number { return n === 0 ? 0 : [n].map((x: number): number => depth(x - 1))[0] + 1; }\nfunction main(): number { return depth(1000); }",
                    "host_1000.ts",
                    FileId(0),
                    &[],
                    &[],
                )
                .expect("compile host 1000")
            })
            .expect("compiler thread")
            .join()
            .expect("compiler did not panic");
        let default_cfg = RuntimeConfig::default();
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(default_cfg.native_stack_size())
                .spawn_scoped(scope, || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime");
                    let run = rt
                        .block_on(default_cfg.run_compiled(&host_1000))
                        .expect("release host re-entry must reach 1000 frames");
                    assert_eq!(run.value.as_deref(), Some("1000"));
                })
                .expect("release thread")
                .join()
                .expect("release thread did not panic");
        });
    }
}
