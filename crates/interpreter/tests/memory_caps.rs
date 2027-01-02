use std::sync::Arc;

use submilli_engine::{
    compile_script, dispatch_main_async,
    runtime::{
        MemoryExhausted, RuntimeConfig, StoreData, Vfs, install_runtime_async,
        install_tenant_limits, is_memory_exhausted,
    },
    stdlib::http::transport::{
        Decompression, DownloadMeta, HttpClient, HttpError, HttpRequest, HttpResponse,
        stream_to_writer,
    },
};
use wasmtime::{Linker, Module};

fn cap_run(src: &str, max_store_bytes: u64) -> wasmtime::Result<()> {
    cap_run_with_host_bytes(src, max_store_bytes)?.0
}

fn cap_run_with_host_bytes(
    src: &str,
    max_store_bytes: u64,
) -> wasmtime::Result<(wasmtime::Result<()>, u64)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let compiled = compile_script(src, "test.subm", submilli_engine::FileId(0), &[], &[])
        .map_err(|d| wasmtime::Error::msg(format!("compile failed: {d:#?}")))?;
    // One engine may serve tenants with smaller caps than its own defaults.
    let cfg = RuntimeConfig::default();
    let engine = cfg.engine()?;
    let data = StoreData::with_vfs_and_cap("test-run".into(), Vfs::tempdir()?, max_store_bytes);
    let mut store = cfg.store(&engine, data)?;
    install_tenant_limits(&mut store);
    let module = Module::new(&engine, &compiled.wasm)?;
    let mut linker = Linker::<StoreData>::new(&engine);
    let result = runtime.block_on(async {
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("runtime initialization fits within cap");
        let instance = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("script globals fit within cap");
        dispatch_main_async(&mut store, &instance).await.map(|_| ())
    });
    Ok((result, store.data().tenant_limits.host_attached_bytes()))
}

/// Asserts `src` ends at the cap rather than in its own `catch`: each program
/// below returns normally from its handler, so reaching one is an `Ok`.
fn assert_cap_ends_the_run(src: &str, max_store_bytes: u64) {
    let err = cap_run(src, max_store_bytes)
        .expect_err("the run should end at the cap, not continue in the handler");
    assert!(
        err.is::<MemoryExhausted>(),
        "expected memory exhaustion, got: {err:#}"
    );
    assert!(is_memory_exhausted(&err));
    assert_eq!(err.to_string(), "memory exhausted");
}

#[test]
fn a_guest_allocation_past_the_cap_is_not_catchable() {
    let src = r#"
class Node {
  next: Node | null;
  constructor(next: Node | null) { this.next = next; }
}
function main(): void {
  let head: Node | null = null;
  try {
    while (true) {
      head = new Node(head);
    }
  } catch (e) {
    head = null;
  } finally {
    head = null;
  }
}
"#;
    assert_cap_ends_the_run(src, 256 * 1024);
}

#[test]
fn a_host_allocation_past_the_cap_is_not_catchable() {
    let src = r#"
function main(): void {
  let text: string = "x";
  try {
    while (true) {
      text = text + text;
    }
  } catch (e) {
    text = "";
  }
}
"#;
    assert_cap_ends_the_run(src, 256 * 1024);
}

#[test]
fn an_allocation_past_the_cap_inside_a_callback_is_not_catchable() {
    let src = r#"
function main(): void {
  const kept: number[][] = [];
  try {
    [1, 2, 3].forEach((seed: number) => {
      while (true) {
        kept.push([seed, seed, seed, seed]);
      }
    });
  } catch (e) {
    kept.pop();
  }
}
"#;
    assert_cap_ends_the_run(src, 256 * 1024);
}

#[test]
fn a_regex_compile_past_the_cap_is_not_catchable() {
    let src = r#"
function main(): void {
  const kept: RegExp[] = [];
  try {
    let i: number = 0;
    while (i < 10) {
      kept.push(new RegExp("abc" + i.toString(), ""));
      i = i + 1;
    }
  } catch (e) {
    kept.pop();
  }
}
"#;
    assert_cap_ends_the_run(src, 128 * 1024);
}

#[test]
fn a_regex_call_past_the_cap_is_not_catchable() {
    let src = r#"
function main(): void {
  const kept: RegExp[] = [];
  try {
    let i: number = 0;
    while (i < 10) {
      kept.push(RegExp("abc" + i.toString()));
      i = i + 1;
    }
  } catch (e) {
    kept.pop();
  }
}
"#;
    assert_cap_ends_the_run(src, 128 * 1024);
}

#[test]
fn a_lookaround_match_past_the_cap_is_not_catchable() {
    // Each group takes a slot in every thread of the matcher.
    let src = r#"
function main(): void {
  const pattern = new RegExp("(?=x)" + "(a)".repeat(2000));
  try {
    pattern.exec("a");
  } catch (e) {
    return;
  }
}
"#;
    assert_cap_ends_the_run(src, 8 * 1024 * 1024);
}

#[test]
fn a_file_handle_past_the_cap_is_not_catchable() {
    let src = r#"
import { lines, writeText } from "submilli:fs";
function main(): void {
  writeText("/data.txt", "alpha\nbeta\ngamma\n");
  const held: Iterator<string>[] = [];
  try {
    let i: number = 0;
    while (i < 500) {
      held.push(lines("/data.txt"));
      i = i + 1;
    }
  } catch (e) {
    held.pop();
  }
}
"#;
    assert_cap_ends_the_run(src, 1024 * 1024);
}

/// Building the error for an ordinary host failure can itself be what reaches
/// the cap: the message for a path that does not exist repeats the path. The
/// run then ends as out of memory, not as a host failure, and not in `catch`.
#[test]
fn an_error_that_cannot_be_built_at_the_cap_ends_the_run_as_memory_exhausted() {
    // 5.6 MB of filler and a 1.5 MB path fit an 8 MiB cap; the message does not.
    let src = r#"
import { lines } from "submilli:fs";
function main(): void {
  const filler = "f".repeat(2800000);
  const path = "/a".repeat(375000);
  try {
    lines(path);
  } catch (e) {
    assert(filler.length > 0, "filler stays live past the failing call");
  }
}
"#;
    assert_cap_ends_the_run(src, 8 * 1024 * 1024);
}

/// The same failure is an ordinary error the program can catch when there is
/// room to build it.
#[test]
fn a_host_error_that_fits_under_the_cap_stays_catchable() {
    let src = r#"
import { lines } from "submilli:fs";
function main(): void {
  const path = "/a".repeat(375000);
  let caught = false;
  try {
    lines(path);
  } catch (e) {
    caught = true;
  }
  assert(caught, "a missing file is an ordinary error");
}
"#;
    cap_run(src, 8 * 1024 * 1024).expect("the error fits and is caught");
}

#[test]
fn tenant_cap_traps_on_excess_growth() {
    let src = r#"
function main(): void {
  let arr: number[] = [];
  let i: number = 0;
  while (i < 10000) {
    arr.push(i);
    i = i + 1;
  }
}
"#;

    // 64 KB: retained elements and geometric backing growth exceed this cap.
    let err = cap_run(src, 64 * 1024).expect_err("cap should reject growth");
    let msg = format!("{err:#}");
    assert!(
        msg.to_lowercase().contains("memory")
            || msg.to_lowercase().contains("oom")
            || msg.to_lowercase().contains("grow"),
        "expected OOM / memory-growth language in trap, got: {msg}"
    );
}

#[test]
fn gc_heap_capacity_returns_sensible_value() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let src = r#"
function main(): void {
  let arr: number[] = [];
  let i: number = 0;
  while (i < 1000) {
    arr.push(i);
    i = i + 1;
  }
}
"#;

    let cfg = RuntimeConfig::default();
    let compiled =
        compile_script(src, "test.subm", submilli_engine::FileId(0), &[], &[]).expect("compile");
    let engine = cfg.engine().expect("engine");
    let data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
    let mut store = cfg.store(&engine, data).expect("store");
    install_tenant_limits(&mut store);
    let module = Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = Linker::<StoreData>::new(&engine);
    let instance = runtime.block_on(async {
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install runtime");
        linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate")
    });
    runtime
        .block_on(dispatch_main_async(&mut store, &instance))
        .expect("run");

    let capacity = store.gc_heap_capacity() as u64;
    let observed = store.data().tenant_limits.observed_bytes();
    assert!(
        observed >= capacity,
        "GC allocations must be charged: {observed} < {capacity}"
    );
    assert!(
        capacity > 0,
        "expected non-zero gc_heap_capacity after allocation"
    );
    assert!(
        capacity <= cfg.max_store_bytes,
        "expected capacity ({capacity}) <= max_store_bytes ({})",
        cfg.max_store_bytes,
    );
}

#[test]
fn small_tenant_can_run_within_its_cap() {
    cap_run(
        "function main(): void { const xs = [1, 2, 3]; assert(xs[2] === 3, \"value\"); }",
        64 * 1024,
    )
    .expect("small live heap fits");
}

#[test]
fn gc_reservation_counts_toward_host_allocations() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let cfg = RuntimeConfig::default();
    let engine = cfg.engine().expect("engine");
    let data =
        StoreData::with_vfs_and_cap("test-run".into(), Vfs::tempdir().expect("vfs"), 128 * 1024);
    let mut store = cfg.store(&engine, data).expect("store");
    install_tenant_limits(&mut store);
    let mut linker = Linker::<StoreData>::new(&engine);
    runtime
        .block_on(install_runtime_async(&mut linker, &mut store))
        .expect("runtime");
    let limits = &store.data().tenant_limits;
    let observed = limits.observed_bytes();
    assert!(
        observed > 0,
        "initial runtime GC reservation must be charged"
    );
    let remaining = limits.max_total_bytes - observed - limits.host_attached_bytes();
    limits
        .charge_host_bytes(remaining)
        .expect("exact aggregate cap");
    assert!(
        limits.charge_host_bytes(1).is_err(),
        "GC plus host bytes exceed cap"
    );
}

/// Emits `remaining` copies of `byte`, then EOF — never materialises the body in a `Vec`.
struct CountingReader {
    remaining: u64,
    byte: u8,
}

impl std::io::Read for CountingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let n = std::cmp::min(buf.len() as u64, self.remaining) as usize;
        buf[..n].fill(self.byte);
        self.remaining -= n as u64;
        Ok(n)
    }
}

struct StreamingByteClient {
    body_size: u64,
}

#[async_trait::async_trait]
impl HttpClient for StreamingByteClient {
    async fn send(&self, _req: &HttpRequest) -> Result<HttpResponse, HttpError> {
        panic!("download must NOT fall back to send")
    }

    async fn download(
        &self,
        req: &HttpRequest,
        writer: &mut (dyn std::io::Write + Send),
    ) -> Result<DownloadMeta, HttpError> {
        let reader = CountingReader {
            remaining: self.body_size,
            byte: b'x',
        };
        let bytes_written =
            stream_to_writer(reader, writer, Decompression::None, req.max_response_size)?;
        Ok(DownloadMeta {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "application/octet-stream".into())],
            final_url: req.url.clone(),
            bytes_written,
        })
    }
}

/// Body flows host-side (download → stream_to_writer → disk), not through the Wasm GC heap.
/// Regression to buffering would trip the cap and `panic!` from `StreamingByteClient::send`.
#[test]
fn download_does_not_count_against_gc_heap_cap() {
    // 256 KB: enough for DownloadResult + working set, well under the body.
    const CAP_BYTES: u64 = 256 * 1024;
    // 4 MB body — 16x the cap; any byte routed to GC heap trips the limiter.
    const BODY_BYTES: u64 = 4 * 1024 * 1024;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let src = r#"
import { download, DownloadResult } from "submilli:http";
function main(): void {
  const r: DownloadResult = download(
    "https://example.test/big.bin",
    "/big.bin",
    { maxBytes: 8388608 }
  );
  assert(r.status === 200, "status 200");
  assert(r.bytesWritten === 4194304, "4 MB written");
  assert(r.path === "/big.bin", "path echoed");
}
"#;

    let compiled = compile_script(
        src,
        "memory_caps.subm",
        submilli_engine::FileId(0),
        &[],
        &[],
    )
    .expect("compile clean");
    let cfg = RuntimeConfig {
        max_store_bytes: CAP_BYTES,
        ..RuntimeConfig::default()
    };
    let engine = cfg.engine().expect("engine");
    let tmp = tempfile::tempdir().expect("tempdir");
    let vfs = Vfs::external(tmp.path().to_path_buf()).expect("external vfs");
    let mut data = StoreData::with_vfs_and_cap("test-run".into(), vfs, CAP_BYTES);
    data.http_client = Arc::new(StreamingByteClient {
        body_size: BODY_BYTES,
    });
    let mut store = cfg.store(&engine, data).expect("store");
    install_tenant_limits(&mut store);
    let module = Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = Linker::<StoreData>::new(&engine);
    let instance = runtime.block_on(async {
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install runtime");
        linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate")
    });
    runtime
        .block_on(dispatch_main_async(&mut store, &instance))
        .expect("main ran without OOM");

    let written = std::fs::metadata(tmp.path().join("big.bin"))
        .expect("file written")
        .len();
    assert_eq!(written, BODY_BYTES, "on-disk file size");

    let observed = store.data().tenant_limits.observed_bytes();
    eprintln!(
        "download_does_not_count_against_gc_heap_cap: \
         body={BODY_BYTES} bytes, observed GC growth={observed} bytes ({}x body)",
        observed as f64 / BODY_BYTES as f64,
    );
    assert!(
        observed < BODY_BYTES,
        "observed GC growth {observed} ≥ body size {BODY_BYTES} — \
         download bytes appear to be flowing through the GC heap"
    );
}

/// `submilli:regex.compile` charges `estimate_regex_bytes()` against `TenantLimits.host_attached_bytes` per compile; exceeding the cap traps.
#[test]
fn regex_host_bytes_cap_traps_on_excess_compiles() {
    // Reserve room for runtime GC; 10 regexes then exceed the remaining host budget.
    let src = r#"
function main(): void {
  let i: number = 0;
  while (i < 10) {
    const re: RegExp = new RegExp("abc" + i.toString(), "");
    assert(re.test("abc" + i.toString()), "should match");
    i = i + 1;
  }
}
"#;

    let err = cap_run(src, 128 * 1024).expect_err("cap should reject compile");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("memory cap exceeded") && msg.contains("host bytes"),
        "expected host allocation cap failure, got: {msg}"
    );
}

/// Each `submilli:fs` reader charges its in-process buffer against
/// `TenantLimits.host_attached_bytes` and refunds it on close. Opening + closing many
/// readers in sequence keeps only one charged at a time, so a tight cap that the
/// accumulated total would blow is never tripped — the old leak-until-`Store::drop`
/// table could not make this guarantee.
#[test]
fn fs_handles_recovered_under_tight_cap() {
    let src = r#"
import { writeText, lines } from "submilli:fs";
function main(): void {
  writeText("/data.txt", "alpha\nbeta\ngamma\n");
  let total: number = 0;
  let round: number = 0;
  while (round < 500) {
    for (const line of lines("/data.txt")) {
      total = total + line.length;
    }
    round = round + 1;
  }
  assert(total === 7000, "counted every line across all rounds");
}
"#;

    // 500 readers × 8 KB ≈ 4 MB if leaked; one-at-a-time it never exceeds the 2 MB cap.
    cap_run(src, 2 * 1024 * 1024).expect("sequential open/close stays under the cap");
}

/// The flip side: readers held open (never closed, kept reachable) keep their bytes
/// charged, so enough of them trip the cap — proving the charge is real, not free.
#[test]
fn fs_handles_held_open_trip_the_cap() {
    let src = r#"
import { lines, writeText } from "submilli:fs";
function main(): void {
  writeText("/data.txt", "alpha\nbeta\ngamma\n");
  const held: Iterator<string>[] = [];
  let i: number = 0;
  while (i < 500) {
    held.push(lines("/data.txt"));
    i = i + 1;
  }
  assert(held.length === 500, "kept every reader open");
}
"#;

    let err = cap_run(src, 1024 * 1024).expect_err("held-open readers should trip the cap");
    let msg = format!("{err:#}");
    assert!(
        msg.to_lowercase().contains("memory") || msg.to_lowercase().contains("cap"),
        "expected memory/cap language in trap, got: {msg}"
    );
}

/// A download stops at the VFS's `size_limit`: the program can catch the refusal,
/// the partial file is gone, and the space it held is free again.
#[test]
fn download_stops_at_the_vfs_size_limit() {
    const LIMIT: u64 = 1024 * 1024;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let src = r#"
import { download } from "submilli:http";
import { exists, writeText } from "submilli:fs";
function main(): void {
  let refused = false;
  try {
    download("https://example.test/big.bin", "/big.bin", { maxBytes: 8388608 });
  } catch (e) {
    refused = e instanceof QuotaExceededError && e instanceof Error && !((e as unknown) instanceof RangeError);
  }
  assert(refused, "a 4 MB download under a 1 MB limit is refused");
  assert(!exists("/big.bin"), "nothing is left behind");
  writeText("/after.txt", "x".repeat(1000000));
}
"#;

    let compiled = compile_script(src, "size_limit.subm", submilli_engine::FileId(0), &[], &[])
        .expect("compile clean");
    let cfg = RuntimeConfig::default();
    let engine = cfg.engine().expect("engine");
    let vfs = Vfs::tempdir().expect("tempdir").with_size_limit(LIMIT);
    let mut data = StoreData::with_vfs("test-run".into(), vfs);
    data.http_client = Arc::new(StreamingByteClient {
        body_size: 4 * 1024 * 1024,
    });
    let mut store = cfg.store(&engine, data).expect("store");
    let module = Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = Linker::<StoreData>::new(&engine);
    let instance = runtime.block_on(async {
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install runtime");
        linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate")
    });
    runtime
        .block_on(dispatch_main_async(&mut store, &instance))
        .expect("main asserts hold");
}

/// A download that overwrites a larger file is counted by its growth over it, and
/// frees the difference, so the space is there for the next write.
#[test]
fn a_download_overwrite_is_counted_by_its_growth() {
    const LIMIT: u64 = 1024 * 1024;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let src = r#"
import { download } from "submilli:http";
import { writeText } from "submilli:fs";
function main(): void {
  download("https://example.test/big.bin", "/big.bin", { maxBytes: 8388608, overwrite: true });
  writeText("/after.txt", "x".repeat(500000));
}
"#;

    let compiled = compile_script(src, "overwrite.subm", submilli_engine::FileId(0), &[], &[])
        .expect("compile clean");
    let cfg = RuntimeConfig::default();
    let engine = cfg.engine().expect("engine");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("big.bin"), vec![b'o'; 900 * 1024]).expect("seed");
    let vfs = Vfs::external(dir.path().to_path_buf())
        .expect("external")
        .with_size_limit(LIMIT);
    let mut data = StoreData::with_vfs("test-run".into(), vfs);
    data.http_client = Arc::new(StreamingByteClient {
        body_size: 400 * 1024,
    });
    let mut store = cfg.store(&engine, data).expect("store");
    let module = Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = Linker::<StoreData>::new(&engine);
    let instance = runtime.block_on(async {
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install runtime");
        linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate")
    });
    runtime
        .block_on(dispatch_main_async(&mut store, &instance))
        .expect("the overwrite freed 500 KB for the next write");
}

#[test]
fn string_builders_past_the_cap_end_the_run() {
    for expression in [
        "\"x\".repeat(1048576)",
        "\"x\".padStart(1048576, \"a\")",
        "\"x\".padEnd(1048576, \"a\")",
        "\"x\".repeat(100000).concat(\"y\".repeat(100000))",
        "\"x\".repeat(100000) + \"y\".repeat(100000)",
        "\"x\".repeat(200000).toUpperCase()",
        "\" x\".repeat(100000).trim()",
    ] {
        let src = format!(
            "function main(): void {{ try {{ const text = {expression}; }} catch (e) {{ }} }}"
        );
        let (result, host_bytes) = cap_run_with_host_bytes(&src, 512 * 1024).unwrap();
        let err = result.expect_err(expression);
        assert!(err.is::<MemoryExhausted>(), "{expression}: {err:#}");
        assert!(
            err.is::<wasmtime::GcHeapOutOfMemory<()>>(),
            "{expression}: the GC limiter refused the result: {err:#}"
        );
        assert_eq!(host_bytes, 0, "{expression}: no native buffer was charged");
    }
}

/// SUB-1668: a builder needs only its inputs and its result under the cap.
/// Each result is 512 KB and fits the 1 MB cap beside its inputs; a native copy
/// of the output (another 512 KB) would push any of them past it.
#[test]
fn string_builders_fit_when_inputs_and_result_fit() {
    for (setup, expression) in [
        ("", "\"ab\".repeat(131072)"),
        ("", "\"x\".padStart(262144, \"ab\")"),
        ("", "\"x\".padEnd(262144, \"ab\")"),
        ("const half = \"x\".repeat(131072);", "half.concat(half)"),
        ("const half = \"x\".repeat(131072);", "half + half"),
    ] {
        let src = format!(
            "function main(): void {{
                {setup}
                const text = {expression};
                assert(text.length === 262144);
            }}"
        );
        cap_run(&src, 1024 * 1024).unwrap_or_else(|err| panic!("{expression}: {err:#}"));
    }
}

/// Case maps and trims read their receiver and write their result in place:
/// each 256 KB receiver and its result fit the 640 KB cap, which a charged
/// native copy of the receiver (another 256 KB) would not.
#[test]
fn string_transforms_fit_when_input_and_result_fit() {
    for expression in [
        "text.toUpperCase()",
        "text.toLowerCase()",
        "text.trim()",
        "text.trimStart()",
        "text.trimEnd()",
    ] {
        let src = format!(
            "function main(): void {{
                const text = \" \".padEnd(131072, \"x\");
                const result = {expression};
                assert(result.length >= 131071);
            }}"
        );
        cap_run(&src, 640 * 1024).unwrap_or_else(|err| panic!("{expression}: {err:#}"));
    }
}

/// A case map whose result outgrows its receiver spills the extra units into a
/// native buffer admitted against the cap. Under the cap it fits; past it the
/// spill's admission ends the run and its reservation is refunded.
#[test]
fn a_growing_case_map_spills_its_extra_units() {
    let fits = "function main(): void {
        const text = \"\\u00df\".repeat(65536).toUpperCase();
        assert(text.length === 131072);
    }";
    cap_run(fits, 1024 * 1024).expect("receiver, guess, spill and result fit");

    let past = "function main(): void {
        try { const text = \"\\u00df\".repeat(100000).toUpperCase(); } catch (e) { }
    }";
    let (result, host_bytes) = cap_run_with_host_bytes(past, 512 * 1024).unwrap();
    let err = result.expect_err("the spill outgrows the cap");
    assert!(err.is::<MemoryExhausted>(), "{err:#}");
    assert!(
        err.is::<submilli_engine::runtime::limits::MemoryCapExceeded>(),
        "the spill's admission refused it: {err:#}"
    );
    assert_eq!(host_bytes, 0, "the spill's reservation was refunded");
}

#[test]
fn string_builder_results_and_range_errors_leave_no_native_charge() {
    let src = r#"
function main(): void {
    assert("ab".repeat(3) === "ababab");
    assert("a".concat("b") === "ab");
    assert("a" + "b" === "ab");
    assert("a".padStart(3, "x") === "xxa");
    assert("a".padEnd(3, "x") === "axx");
    for (let i = 0; i < 20; i++) {
        try { const bad = "x".repeat(-1); } catch (e) { }
        try { const bad = "x".padStart(33554433, "a"); } catch (e) { }
    }
}
"#;
    let (result, host_bytes) = cap_run_with_host_bytes(src, 256 * 1024).unwrap();
    result.expect("successful builders and catchable range errors");
    assert_eq!(host_bytes, 0);
}

#[test]
fn object_assign_array_growth_past_the_cap_is_not_catchable() {
    let source = r#"
function main(): void {
  const target: number[] = [];
  const source: Record<string, number> = { "65536": 1 };
  try { Object.assign(target, source); } catch (e) { }
}
"#;
    assert_cap_ends_the_run(source, 256 * 1024);
}
