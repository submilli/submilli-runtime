//! A read of `Map#size` or `Set#size`, and a write of `RegExp#lastIndex`,
//! calls the class's vtable slot: no field of a subclass can shadow a built-in
//! accessor, so the access neither scans the instance's names nor goes
//! through its closure. A loop over a regex's matches reads the input once.

use submilli_engine::{compile_script, runtime::RuntimeConfig};

fn run(body: &str, fuel: u64) -> wasmtime::Result<()> {
    let source = format!(
        "class Tally extends Map<string, number> {{}}\nfunction main(): void {{\n{body}\n}}\n"
    );
    let compiled = compile_script(&source, "test.ts", submilli_engine::FileId(0), &[], &[])
        .unwrap_or_else(|diagnostics| panic!("compile failed: {diagnostics:#?}"));
    let cfg = RuntimeConfig {
        fuel,
        ..RuntimeConfig::default()
    };
    pollster::block_on(cfg.run_compiled(&compiled)).map(|_| ())
}

#[test]
fn size_reads_cost_a_slot_call() {
    // About 1.6 million: some 50 fuel a read. A read through the instance's
    // closure cost about 1,250 a `Map` and 1,720 a `Set`, over 40 million.
    run(
        r#"const map = new Map<string, number>([["a", 1]]);
const set = new Set<number>([1, 2]);
const tally = new Tally([["x", 1]]);
let total = 0;
for (let i = 0; i < 10000; i++) total = total + map.size + set.size + tally.size;
if (total !== 40000) throw new Error(`total ${total}`);"#,
        3_000_000,
    )
    .expect("the reads fit the budget");
}

#[test]
fn regexp_last_index_writes_cost_a_slot_call() {
    // About 1.75 million: three accesses an iteration. A write through the
    // instance's setter closure cost about 1,000, over 20 million in all.
    run(
        r#"const re = /a/g;
let total = 0;
for (let i = 0; i < 10000; i++) {
  re.lastIndex = i;
  re.lastIndex++;
  total = total + re.lastIndex;
}
if (total !== 50005000) throw new Error(`total ${total}`);"#,
        3_000_000,
    )
    .expect("the writes fit the budget");
}

#[test]
fn a_loop_over_lookaround_matches_decides_the_lookarounds_once() {
    // Deciding them reads the whole input, about 100,000 fuel a regex, and the
    // loop runs 2,000 searches: over 200 million if each one did.
    run(
        r#"const text = "ab1 ".repeat(1000);
const word = /(?<![a-z])[a-z]+(?=\d)/g;
const digit = /(?<=[a-z])\d(?! x)/g;
let found = 0;
while (word.test(text) && digit.exec(text) !== null) found++;
if (found !== 1000) throw new Error(`found ${found}`);"#,
        3_000_000,
    )
    .expect("the searches fit the budget");
}

#[test]
fn a_lookaround_search_that_exhausts_the_fuel_ends_the_run() {
    let error = run(
        r#"const text = "a".repeat(1000000);
try {
  /(?!b)c/.test(text);
} catch (error) {
  console.log("caught");
}"#,
        2_000_000,
    )
    .expect_err("the search costs more than the budget");
    assert!(
        matches!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(wasmtime::Trap::OutOfFuel)
        ),
        "{error:#}"
    );
}
