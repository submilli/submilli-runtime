//! Tests for `submilli:csv`: RFC 4180 semantics, streaming VFS reads, options
//! validation, security gates (`allow`/`deny`/`ask-human`), durable replay fuel,
//! symlink escape refusal, and 4.7 MB / 45,000-row × 11-column speed & memory benchmark.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use crate::compile_script;
use crate::runtime::approvals::{
    ApprovalError, ApprovalOutcome, ApprovalProvider, ApprovalRequest, Approver, AskRule,
};
use crate::runtime::durable::EffectId;
use crate::runtime::effects::testing::MemoryHistory;
use crate::runtime::limits::ExecutionUsage;
use crate::runtime::security::{CheckOutcome, SecurityCheck};
use crate::runtime::{RuntimeConfig, StoreData, Vfs, dispatch_main_async, install_runtime_async};

async fn run_with_data_timed(
    source: &str,
    data: StoreData,
) -> wasmtime::Result<(Option<String>, ExecutionUsage, u64, std::time::Duration)> {
    let compiled =
        compile_script(source, "csv_test.ts", crate::FileId(0), &[], &[]).expect("compile clean");
    let cfg = RuntimeConfig::default();
    let initial_fuel = cfg.fuel;
    let engine = cfg.engine().expect("engine");
    let mut store = cfg.store_async(&engine, data).expect("store");
    crate::runtime::limits::install_tenant_limits(&mut store);
    let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .expect("install");
    let inst = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("instantiate");
    let t0 = Instant::now();
    let result = dispatch_main_async(&mut store, &inst).await?;
    let elapsed = t0.elapsed();
    let usage = ExecutionUsage::capture(&store, initial_fuel).expect("usage");
    let live_host_bytes = store.data().tenant_limits.host_attached_bytes();
    Ok((result, usage, live_host_bytes, elapsed))
}

async fn run_with_data(
    source: &str,
    data: StoreData,
) -> wasmtime::Result<(Option<String>, ExecutionUsage, u64)> {
    let (result, usage, live_host_bytes, _) = run_with_data_timed(source, data).await?;
    Ok((result, usage, live_host_bytes))
}

async fn run(source: &str) -> Option<String> {
    let data = StoreData::with_vfs("csv-test".into(), Vfs::tempdir().expect("tempdir"));
    let (result, _, live_host_bytes) = run_with_data(source, data).await.expect("run succeeded");
    assert_eq!(
        live_host_bytes, 0,
        "all HostBytes must be refunded after execution"
    );
    result
}

#[tokio::test]
async fn parse_rows_rfc4180_and_edge_cases() {
    let source = r#"
        import { parseRows } from "submilli:csv";
        function main(): void {
            // Empty input
            assert(parseRows("").length === 0, "empty input");

            // Quotes, embedded commas, embedded newlines, escaped double quotes, CRLF and LF
            const text = "a,b,c\r\n\"hello, world\",\"line1\nline2\",\"say \"\"hi\"\"\"\n1,2,3";
            const rows = parseRows(text);
            assert(rows.length === 3, "3 rows");
            assert(rows[0].join("|") === "a|b|c", "header row");
            assert(rows[1][0] === "hello, world", "embedded comma");
            assert(rows[1][1] === "line1\nline2", "embedded newline");
            assert(rows[1][2] === "say \"hi\"", "escaped quotes");
            assert(rows[2].join("|") === "1|2|3", "last row without trailing newline");

            // Trailing newline does not add a spurious row
            assert(parseRows("x,y\n1,2\n").length === 2, "trailing newline");

            // Ragged rows preserve field counts
            const ragged = parseRows("a,b\n1\n1,2,3,4\n");
            assert(ragged.length === 3, "ragged length");
            assert(ragged[0].length === 2, "row 0 len");
            assert(ragged[1].length === 1 && ragged[1][0] === "1", "row 1 len");
            assert(ragged[2].length === 4 && ragged[2][3] === "4", "row 2 len");

            // Custom delimiter (TSV & semicolon)
            const tsv = parseRows("a\tb\n1\t2\n", { delimiter: "\t" });
            assert(tsv.length === 2 && tsv[1][1] === "2", "tab delimiter");
            const semi = parseRows("a;b\n\"x;y\";z\n", { delimiter: ";" });
            assert(semi[1][0] === "x;y" && semi[1][1] === "z", "semicolon delimiter");

            // UTF-8 BOM stripped before parsing
            const bom = "\uFEFFcol1,col2\nval1,val2\n";
            const bomRows = parseRows(bom);
            assert(bomRows[0][0] === "col1", "BOM stripped from first field");

            // skipRows skips physical prose lines with stray unclosed quotes before CSV parsing
            const preamble = "\uFEFFReport title with \"unclosed quote\r\nGenerated on 2026-01-01\na,b\n1,2\n3,4\n";
            const skipped = parseRows(preamble, { skipRows: 2 });
            assert(skipped.length === 3, "skipped 2 preamble lines");
            assert(skipped[0][0] === "a" && skipped[2][1] === "4", "parsed after skipRows");

            // offset and limit pagination
            const paged = parseRows(preamble, { skipRows: 2, offset: 1, limit: 1 });
            assert(paged.length === 1 && paged[0][0] === "1" && paged[0][1] === "2", "offset+limit");

            // limit: 0 returns []
            assert(parseRows("a,b\n1,2\n", { limit: 0 }).length === 0, "limit 0");
            // offset past EOF returns []
            assert(parseRows("a,b\n1,2\n", { offset: 100 }).length === 0, "offset past EOF");
        }
    "#;
    run(source).await;
}

#[tokio::test]
async fn parse_records_headers_duplicates_ragged_columns_and_mutation_isolation() {
    let source = r#"
        import { parseRecords } from "submilli:csv";
        function main(): void {
            // Empty & header-only
            assert(parseRecords("").length === 0, "empty input");
            assert(parseRecords("a,b,c\n").length === 0, "header only");

            // BOM + skipRows + duplicate headers (last-column-wins) + ragged rows
            const text = "\uFEFF\"unclosed preamble\nname,val,name\nalice,10,alice2\nbob\ncharlie,30,charlie2,extra1,extra2\n";
            const recs = parseRecords(text, { skipRows: 1 });
            assert(recs.length === 3, "3 records");
            assert(recs[0]["name"] === "alice2" && recs[0]["val"] === "10", "duplicate header last-column-wins");
            assert(recs[1]["name"] === "" && recs[1]["val"] === "", "short row padded with empty string");
            assert(recs[2]["name"] === "charlie2" && recs[2]["val"] === "30", "extra trailing fields ignored");
            assert(Object.keys(recs[2]).length === 2, "no unnamed keys created");

            // Column projection + offset + limit
            const proj = parseRecords("z,a,m\n1,2,3\n4,5,6\n7,8,9\n", {
                columns: ["m", "a", "m"],
                offset: 1,
                limit: 1,
            });
            assert(proj.length === 1, "1 projected record");
            assert(Object.keys(proj[0]).join(",") === "a,m", "canonical sorted keys");
            assert(proj[0]["a"] === "5" && proj[0]["m"] === "6", "projected values");

            // Empty columns projection still produces empty objects per row
            const emptyProj = parseRecords("a,b\n1,2\n3,4\n", { columns: [] });
            assert(emptyProj.length === 2 && Object.keys(emptyProj[0]).length === 0, "empty columns projection");

            // Missing column throws catchable TypeError naming the column (even with limit: 0 or empty input)
            let missingCount = 0;
            try {
                parseRecords("a,b\n1,2\n", { columns: ["a", "nope"] });
            } catch (e: TypeError) {
                if (e.message.includes("nope")) missingCount += 1;
            }
            try {
                parseRecords("a,b\n1,2\n", { columns: ["nope"], limit: 0 });
            } catch (e: TypeError) {
                if (e.message.includes("nope")) missingCount += 1;
            }
            try {
                parseRecords("", { columns: ["nope"] });
            } catch (e: TypeError) {
                if (e.message.includes("nope")) missingCount += 1;
            }
            assert(missingCount === 3, "all 3 missing column cases threw TypeError");

            // Dynamic property mutations on one row must NEVER alias another row's shape
            const rows = parseRecords("a,b\n1,2\n3,4\n");
            rows[0]["a"] = "mutated";
            rows[0]["extra"] = "added";
            assert(rows[0]["a"] === "mutated", "row 0 mutated");
            assert(rows[0]["extra"] === "added", "row 0 added prop");
            assert(rows[0]["b"] === "2", "row 0 b intact");
            assert(rows[1]["a"] === "3", "row 1 a intact");
            assert(rows[1]["b"] === "4", "row 1 b intact");
            assert(rows[1]["extra"] === undefined, "row 1 has no extra prop");
            assert(Object.keys(rows[1]).join(",") === "a,b", "row 1 keys intact");
        }
    "#;
    run(source).await;
}

#[tokio::test]
async fn stringify_roundtrip_and_options() {
    let source = r#"
        import { parseRows, stringify } from "submilli:csv";
        function main(): void {
            assert(stringify([]) === "", "empty rows");
            const rows = [
                ["name", "note", "quote"],
                ["alice", "a,b", "say \"hi\""],
                ["bob", "line1\nline2", "plain"],
            ];
            const lf = stringify(rows);
            assert(lf === "name,note,quote\nalice,\"a,b\",\"say \"\"hi\"\"\"\nbob,\"line1\nline2\",plain\n", "LF output");
            const back = parseRows(lf);
            assert(back.length === 3 && back[1][1] === "a,b" && back[1][2] === "say \"hi\"" && back[2][1] === "line1\nline2", "roundtrip");

            const crlf = stringify([["a", "b"], ["1", "2"]], { delimiter: ";", lineEnding: "\r\n" });
            assert(crlf === "a;b\r\n1;2\r\n", "custom delimiter + CRLF");

            // Ragged rows, empty single-cell rows, and 0-column rows stringify cleanly
            const ragged = stringify([["a", "b"], ["1"], ["1", "2", "3"]]);
            assert(ragged === "a,b\n1\n1,2,3\n", "ragged stringify");
            const emptyCell = stringify([["a"], [""], ["b"]]);
            assert(emptyCell === "a\n\"\"\nb\n", "empty single cell quoted to survive roundtrip");
            const emptyCellBack = parseRows(emptyCell);
            assert(emptyCellBack.length === 3 && emptyCellBack[1].length === 1 && emptyCellBack[1][0] === "", "empty cell roundtrips");
            assert(stringify([[]]) === "\"\"\n", "0-column row writes empty quoted record");
            assert(stringify([["a"], [], ["b"]]) === "a\n\"\"\nb\n", "0-column inner row writes empty quoted record");
        }
    "#;
    run(source).await;
}

#[tokio::test]
async fn read_stops_early_on_limit_and_handles_invalid_utf8_lossily() {
    let dir = tempfile::tempdir().unwrap();
    // Create a ~1.2 MB CSV (>4× 256 KiB chunks) so stopping on `limit: 2` reads only 1 chunk.
    let mut big = String::from("id,payload\n");
    for i in 0..16_000usize {
        use std::fmt::Write;
        let _ = writeln!(
            big,
            "{i:06},aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }
    assert!(big.len() > 1_000_000);
    std::fs::write(dir.path().join("many_chunks.csv"), &big).unwrap();

    // Invalid UTF-8 bytes in a CSV file should decode lossily to U+FFFD without panicking.
    std::fs::write(dir.path().join("lossy.csv"), b"k,v\nabc,bad\xFF\xFEutf8\n").unwrap();

    let limit_src = r#"
        import { readRows } from "submilli:csv";
        function main(): string {
            const rows = readRows("/many_chunks.csv", { limit: 2 });
            return rows.length.toString() + "|" + rows[1][0];
        }
    "#;
    let full_src = r#"
        import { readRows } from "submilli:csv";
        function main(): string {
            const rows = readRows("/many_chunks.csv");
            return rows.length.toString();
        }
    "#;
    let (limit_out, limit_usage, limit_live) = run_with_data(
        limit_src,
        StoreData::with_vfs(
            "csv-limit".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("limit read");
    assert_eq!(limit_live, 0);
    assert_eq!(limit_out.as_deref(), Some("2|000000"));

    let (full_out, full_usage, full_live) = run_with_data(
        full_src,
        StoreData::with_vfs(
            "csv-full".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("full read");
    assert_eq!(full_live, 0);
    assert_eq!(full_out.as_deref(), Some("16001"));
    assert!(
        limit_usage.host_fuel * 3 < full_usage.host_fuel,
        "limit: 2 should stop after first chunk (limit_fuel={}, full_fuel={})",
        limit_usage.host_fuel,
        full_usage.host_fuel
    );

    let lossy_src = r#"
        import { readRecords } from "submilli:csv";
        function main(): void {
            const recs = readRecords("/lossy.csv");
            assert(recs.length === 1, "1 lossy row");
            assert(recs[0]["k"] === "abc", "valid col intact");
            assert(recs[0]["v"] === "bad\uFFFD\uFFFDutf8", "invalid utf8 replaced with U+FFFD");
        }
    "#;
    let (_, _, lossy_live) = run_with_data(
        lossy_src,
        StoreData::with_vfs(
            "csv-lossy".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("lossy utf8");
    assert_eq!(lossy_live, 0);
}

#[tokio::test]
async fn invalid_options_throw_catchable_type_or_range_errors() {
    let source = r#"
        import { parseRows, parseRecords, stringify } from "submilli:csv";
        function expectRange(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e: RangeError) { ok = true; }
            assert(ok, "expected RangeError: " + label);
        }
        function expectType(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e: TypeError) { ok = true; }
            assert(ok, "expected TypeError: " + label);
        }
        class FakeOpts {
            delimiter: string = ",";
        }
        function main(): void {
            // Invalid skipRows / offset / limit
            expectRange(() => { parseRows("a\n", { skipRows: -1 }); }, "negative skipRows");
            expectRange(() => { parseRows("a\n", { skipRows: 1.5 }); }, "fractional skipRows");
            expectRange(() => { parseRows("a\n", { offset: NaN }); }, "NaN offset");
            expectRange(() => { parseRows("a\n", { limit: Infinity }); }, "Infinity limit");
            expectRange(() => { parseRows("a\n", { limit: -Infinity }); }, "-Infinity limit");
            expectRange(() => { parseRows("a\n", { offset: -2 }); }, "negative offset");

            // Invalid delimiter
            expectType(() => { parseRows("a\n", { delimiter: "" }); }, "empty delimiter");
            expectType(() => { parseRows("a\n", { delimiter: ",," }); }, "multi-char delimiter");
            expectType(() => { parseRows("a\n", { delimiter: "é" }); }, "non-ASCII delimiter");
            expectType(() => { parseRows("a\n", { delimiter: "\r" }); }, "CR delimiter");
            expectType(() => { parseRows("a\n", { delimiter: "\n" }); }, "LF delimiter");
            expectType(() => { parseRows("a\n", { delimiter: "\"" }); }, "quote delimiter");
            expectType(() => { stringify([["a"]], { delimiter: "\n" }); }, "stringify LF delimiter");

            // Invalid lineEnding
            expectType(() => { stringify([["a"]], { lineEnding: "\r" as "\n" }); }, "invalid lineEnding");

            // Non-plain options objects (class instance, class with getter, array)
            expectType(() => { parseRows("a\n", new FakeOpts() as { delimiter?: string }); }, "class instance options");
            expectType(() => { parseRows("a\n", ([] as unknown) as { delimiter?: string }); }, "array options");
            expectType(() => { parseRecords("a\n", new FakeOpts() as { delimiter?: string }); }, "class instance record options");
            expectType(() => { stringify([["a"]], new FakeOpts() as { delimiter?: string }); }, "class instance stringify options");
        }
    "#;
    run(source).await;
}

#[tokio::test]
async fn read_rows_and_records_streaming_chunks_and_utf8_boundary() {
    let dir = tempfile::tempdir().unwrap();
    // Place a multi-byte UTF-8 character (`€`, 3 bytes) right across the 256 KiB chunk boundary.
    let mut file_bytes: Vec<u8> = Vec::new();
    file_bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]); // UTF-8 BOM
    file_bytes.extend_from_slice(b"Preamble \"unclosed\r\n");
    file_bytes.extend_from_slice(b"id,note,tag\n");
    let mut row_count = 0usize;
    while file_bytes.len() < 256 * 1024 - 1 {
        let line = format!("{row_count},hello,tag{row_count}\n");
        if file_bytes.len() + line.len() >= 256 * 1024 - 1 {
            break;
        }
        file_bytes.extend_from_slice(line.as_bytes());
        row_count += 1;
    }
    // Pad so the 3-byte `€` character straddles byte offset 262,144 (256 KiB).
    let prefix = format!("{row_count},");
    let pad_len = (256usize * 1024 - 1).saturating_sub(file_bytes.len() + prefix.len());
    file_bytes.extend_from_slice(prefix.as_bytes());
    file_bytes.extend(std::iter::repeat_n(b'x', pad_len));
    file_bytes.extend_from_slice("€end,boundary\n".as_bytes());
    let boundary_row = row_count;
    row_count += 1;
    file_bytes.extend_from_slice(format!("{row_count},after,last\n").as_bytes());
    row_count += 1;

    std::fs::write(dir.path().join("boundary.csv"), &file_bytes).unwrap();
    let vfs = Vfs::external(dir.path().to_path_buf()).unwrap();

    let source = format!(
        r#"
        import {{ readRows, readRecords }} from "submilli:csv";
        function main(): void {{
            const rows = readRows("/boundary.csv", {{ skipRows: 1 }});
            assert(rows.length === {}, "header + data rows");
            assert(rows[0][0] === "id", "header row");
            const boundaryNote = rows[{}][1];
            assert(boundaryNote.endsWith("€end"), "UTF-8 straddling 256 KiB boundary intact");

            const recs = readRecords("/boundary.csv", {{
                skipRows: 1,
                offset: {boundary_row},
                limit: 2,
                columns: ["note", "tag"],
            }});
            assert(recs.length === 2, "2 paginated records");
            assert(recs[0]["note"].endsWith("€end") && recs[0]["tag"] === "boundary", "boundary record");
            assert(recs[1]["note"] === "after" && recs[1]["tag"] === "last", "last record");
        }}
    "#,
        row_count + 1,
        boundary_row + 1
    );
    let data = StoreData::with_vfs("csv-boundary".into(), vfs);
    let (_, _, live) = run_with_data(&source, data).await.expect("boundary run");
    assert_eq!(live, 0);
}

#[tokio::test]
async fn capability_gating_allow_deny_ask_human_and_fs_errors() {
    struct DenyFsRead;
    impl SecurityCheck for DenyFsRead {
        fn check(
            &self,
            _caller: &str,
            capability: &str,
            _context: &serde_json::Value,
        ) -> CheckOutcome {
            if capability == "fs.read" {
                CheckOutcome::Deny {
                    rule: None,
                    reason: "denied fs.read in test".into(),
                }
            } else {
                CheckOutcome::Allow { rule: None }
            }
        }
    }

    struct AskFsRead;
    impl SecurityCheck for AskFsRead {
        fn check(
            &self,
            _caller: &str,
            capability: &str,
            _context: &serde_json::Value,
        ) -> CheckOutcome {
            if capability == "fs.read" {
                CheckOutcome::Ask {
                    approver: Approver::Human,
                    rule: AskRule {
                        caller: "main".into(),
                        index: 0,
                        name: None,
                        filter: None,
                    },
                }
            } else {
                CheckOutcome::Allow { rule: None }
            }
        }
    }

    struct ApproveAll;
    impl ApprovalProvider for ApproveAll {
        fn request<'a>(
            &'a self,
            _effect_id: EffectId,
            _request: &'a ApprovalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<ApprovalOutcome, ApprovalError>> + Send + 'a>>
        {
            Box::pin(async { Ok(ApprovalOutcome::Approved { reason: None }) })
        }
    }

    struct DeclineAll;
    impl ApprovalProvider for DeclineAll {
        fn request<'a>(
            &'a self,
            _effect_id: EffectId,
            _request: &'a ApprovalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<ApprovalOutcome, ApprovalError>> + Send + 'a>>
        {
            Box::pin(async {
                Ok(ApprovalOutcome::Denied {
                    reason: Some("nope".into()),
                })
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ok.csv"), "a,b\n1,2\n").unwrap();
    std::fs::create_dir(dir.path().join("subdir")).unwrap();
    std::fs::write(outside.path().join("secret.csv"), "s\n1\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside.path().join("secret.csv"),
        dir.path().join("escape.csv"),
    )
    .unwrap();

    // 1. Denied caller gets PermissionDeniedError BEFORE options validation or disk access!
    let mut denied_data = StoreData::with_vfs(
        "csv-deny".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    denied_data.security_check = Arc::new(DenyFsRead);
    let deny_src = r#"
        import { readRows, readRecords, parseRows } from "submilli:csv";
        function main(): void {
            // Pure compute still works when fs.read is denied.
            assert(parseRows("x,y\n1,2\n").length === 2, "parseRows works");

            let denied = 0;
            try { readRows("/ok.csv", { skipRows: -1 }); } catch (e: PermissionDeniedError) {
                assert(e.capability === "fs.read", "readRows cap");
                denied += 1;
            }
            try { readRecords("/missing.csv", { delimiter: "\n" }); } catch (e: PermissionDeniedError) {
                assert(e.capability === "fs.read", "readRecords cap");
                denied += 1;
            }
            assert(denied === 2, "both denied before options validation");
        }
    "#;
    run_with_data(deny_src, denied_data)
        .await
        .expect("denied test");

    // 2. ask-human approval succeeds when approved
    let mut ask_data = StoreData::with_vfs(
        "csv-ask".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    ask_data.security_check = Arc::new(AskFsRead);
    ask_data.approval_provider = Some(Arc::new(ApproveAll));
    let ask_src = r#"
        import { readRows, readRecords } from "submilli:csv";
        function main(): void {
            assert(readRows("/ok.csv").length === 2, "approved readRows");
            assert(readRecords("/ok.csv")[0]["b"] === "2", "approved readRecords");
        }
    "#;
    run_with_data(ask_src, ask_data)
        .await
        .expect("ask-human approved test");

    // 2b. ask-human declined throws catchable PermissionDeniedError
    let mut decline_data = StoreData::with_vfs(
        "csv-ask-decline".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    decline_data.security_check = Arc::new(AskFsRead);
    decline_data.approval_provider = Some(Arc::new(DeclineAll));
    let decline_src = r#"
        import { readRows } from "submilli:csv";
        function main(): void {
            let caught = false;
            try { readRows("/ok.csv"); } catch (e: PermissionDeniedError) {
                caught = e.capability === "fs.read";
            }
            assert(caught, "declined ask-human throws PermissionDeniedError");
        }
    "#;
    run_with_data(decline_src, decline_data)
        .await
        .expect("ask-human declined test");

    // 3. Directory refusal, missing file, and symlink escape refusal
    let fs_err_data = StoreData::with_vfs(
        "csv-fs-err".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    let fs_err_src = r#"
        import { readRows, readRecords } from "submilli:csv";
        function expectError(fn: () => void, label: string): void {
            let caught = false;
            try { fn(); } catch (e) { caught = true; }
            assert(caught, "expected error: " + label);
        }
        function main(): void {
            expectError(() => { readRows("/subdir"); }, "directory readRows");
            expectError(() => { readRecords("/subdir"); }, "directory readRecords");
            expectError(() => { readRows("/nope.csv"); }, "missing file");
            expectError(() => { readRows("/nope.csv", { limit: 0 }); }, "missing file limit 0");
            expectError(() => { readRows("/escape.csv"); }, "symlink escape");
            expectError(() => { readRecords("/escape.csv"); }, "symlink escape records");
        }
    "#;
    run_with_data(fs_err_src, fs_err_data)
        .await
        .expect("fs error checks");
}

#[tokio::test]
async fn retained_output_ceiling_throws_catchable_range_error() {
    let dir = tempfile::tempdir().unwrap();
    let payload = "a,b\n".to_string() + &"1234567890,abcdefghij\n".repeat(200);
    std::fs::write(dir.path().join("big.csv"), &payload).unwrap();

    let mut data = StoreData::with_vfs(
        "csv-cap".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    data.fs_max_read_size = 512;

    let source = r#"
        import { parseRows, parseRecords, readRows, readRecords, stringify } from "submilli:csv";
        function expectRange(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e: RangeError) { ok = true; }
            assert(ok, "expected RangeError: " + label);
        }
        function main(): void {
            // Full read exceeds 512-byte cap
            expectRange(() => { readRows("/big.csv"); }, "readRows cap");
            expectRange(() => { readRecords("/big.csv"); }, "readRecords cap");

            // Paginated read with small limit stays under the 512-byte cap even though file is >4 KB!
            const page = readRecords("/big.csv", { offset: 150, limit: 3 });
            assert(page.length === 3 && page[0]["a"] === "1234567890", "paginated read succeeds under cap");

            // parseRows / parseRecords / stringify enforce cap too
            let bigText = "a,b\n";
            for (let i = 0; i < 60; i++) { bigText += "1234567890,abcdefghij\n"; }
            expectRange(() => { parseRows(bigText); }, "parseRows cap");
            expectRange(() => { parseRecords(bigText); }, "parseRecords cap");
            const rows: string[][] = [];
            for (let i = 0; i < 40; i++) { rows.push(["1234567890", "abcdefghij"]); }
            expectRange(() => { stringify(rows); }, "stringify cap");
        }
    "#;
    let (_, _, live) = run_with_data(source, data).await.expect("cap test");
    assert_eq!(live, 0);
}

#[tokio::test]
async fn durable_replay_preserves_results_without_double_charging_io_or_parse_fuel() {
    let dir = tempfile::tempdir().unwrap();
    let mut content = String::from("k,v\n");
    for i in 0..500 {
        content.push_str(&format!("key_{i:04},value_payload_{i:04}_padding_text\n"));
    }
    let file_path = dir.path().join("durable.csv");
    std::fs::write(&file_path, &content).unwrap();

    let source = r#"
        import { readRows, readRecords } from "submilli:csv";
        function main(): string {
            const rows = readRows("/durable.csv", { offset: 499, limit: 2 });
            const recs = readRecords("/durable.csv", { offset: 498, limit: 2, columns: ["v"] });
            return rows[0][0] + "|" + rows[1][0] + "|" + recs[0]["v"] + "|" + recs[1]["v"];
        }
    "#;

    let history = Arc::new(MemoryHistory::default());

    // Live run
    let mut live_data = StoreData::with_vfs(
        "csv-live".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    live_data.effects = Some(history.clone());
    let (live_out, live_usage, live_bytes) = run_with_data(source, live_data).await.expect("live");
    assert_eq!(live_bytes, 0);
    assert_eq!(history.recorded_len(), 2, "two csv read effects recorded");

    // Delete the file from disk before replay!
    std::fs::remove_file(&file_path).unwrap();
    history.replay();

    let mut replay_data = StoreData::with_vfs(
        "csv-replay".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    replay_data.effects = Some(history.clone());
    let (replay_out, replay_usage, replay_bytes) =
        run_with_data(source, replay_data).await.expect("replay");
    assert_eq!(replay_bytes, 0);
    assert_eq!(live_out, replay_out, "replay returns identical output");
    assert_eq!(
        replay_out.as_deref(),
        Some("key_0498|key_0499|value_payload_0498_padding_text|value_payload_0499_padding_text")
    );
    // Replay decodes only the small 2-row recorded outcomes instead of re-reading and
    // re-parsing all 500 rows (~20 KB) from disk, so host fuel on replay must be lower!
    assert!(
        replay_usage.host_fuel < live_usage.host_fuel,
        "replay should not double-charge disk IO/parse fuel (live={}, replay={})",
        live_usage.host_fuel,
        replay_usage.host_fuel
    );
}

/// Performance & 50 MB tenant memory cap benchmark: 4.7 MB / 45,000-row × 11-column CSV
/// for BOTH `readRows` and `readRecords` under default 50 MB `RuntimeConfig`.
#[tokio::test]
async fn large_45k_rows_11_cols_fits_default_50mb_cap_and_is_fast() {
    let dir = tempfile::tempdir().unwrap();
    let mut csv = String::with_capacity(5 * 1024 * 1024);
    csv.push_str(
        "order_id,customer_id,region,segment,category,product_sku,status,currency,qty,unit_price,created_at\n",
    );
    for i in 0..45_000usize {
        use std::fmt::Write;
        let _ = writeln!(
            csv,
            "ORD-{i:06},CUST-{:05},us-east-{},enterprise,dc-hardware,SKU-{:04}-PRO,shipped,USD,{},{}.99,2026-01-{:02}T12:00Z",
            i % 9_999,
            (i % 4) + 1,
            i % 500,
            (i % 20) + 1,
            10 + (i % 900),
            (i % 28) + 1
        );
    }
    assert!(
        csv.len() >= 4_700_000 && csv.len() <= 5_200_000,
        "generated CSV should be ~4.7 MB, got {} bytes",
        csv.len()
    );
    std::fs::write(dir.path().join("orders.csv"), &csv).unwrap();

    // 1. readRows benchmark
    let rows_source = r#"
        import { readRows } from "submilli:csv";
        function main(): string {
            const rows = readRows("/orders.csv");
            return rows.length.toString() + "|" + rows[0][0] + "|" + rows[45000][0] + "|" + rows[45000][10];
        }
    "#;
    let rows_data = StoreData::with_vfs(
        "csv-bench-rows".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    let (rows_out, rows_usage, rows_live, rows_elapsed) =
        run_with_data_timed(rows_source, rows_data)
            .await
            .expect("readRows 45K");
    let rows_ms = rows_elapsed.as_millis();
    assert_eq!(
        rows_out.as_deref(),
        Some("45001|order_id|ORD-044999|2026-01-04T12:00Z")
    );
    assert_eq!(rows_live, 0, "all HostBytes refunded after readRows");
    assert!(
        rows_usage.memory_peak <= crate::runtime::limits::DEFAULT_MAX_STORE_BYTES,
        "readRows peak memory {} exceeded 50 MB cap",
        rows_usage.memory_peak
    );

    // 2. readRecords benchmark
    let records_source = r#"
        import { readRecords } from "submilli:csv";
        function main(): string {
            const recs = readRecords("/orders.csv");
            return recs.length.toString() + "|" + recs[0]["order_id"] + "|" + recs[44999]["order_id"] + "|" + recs[44999]["created_at"];
        }
    "#;
    let records_data = StoreData::with_vfs(
        "csv-bench-records".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    let (records_out, records_usage, records_live, records_elapsed) =
        run_with_data_timed(records_source, records_data)
            .await
            .expect("readRecords 45K");
    let records_ms = records_elapsed.as_millis();
    assert_eq!(
        records_out.as_deref(),
        Some("45000|ORD-000000|ORD-044999|2026-01-04T12:00Z")
    );
    assert_eq!(records_live, 0, "all HostBytes refunded after readRecords");
    assert!(
        records_usage.memory_peak <= crate::runtime::limits::DEFAULT_MAX_STORE_BYTES,
        "readRecords peak memory {} exceeded 50 MB cap",
        records_usage.memory_peak
    );

    eprintln!(
        "submilli:csv 45K×11 ({:.2} MB) benchmark: readRows={}ms (peak={:.2} MB), readRecords={}ms (peak={:.2} MB)",
        csv.len() as f64 / (1024.0 * 1024.0),
        rows_ms,
        rows_usage.memory_peak as f64 / (1024.0 * 1024.0),
        records_ms,
        records_usage.memory_peak as f64 / (1024.0 * 1024.0),
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            rows_ms < 500,
            "release readRows 45K×11 took {rows_ms}ms (expected < 500ms)"
        );
        assert!(
            records_ms < 500,
            "release readRecords 45K×11 took {records_ms}ms (expected < 500ms)"
        );
    }
}

#[tokio::test]
async fn bom_on_slice_boundaries_double_bom_and_partial_bom_prefixes() {
    // 1. P1 regression: `\uFEFF` landing on or right before the 64 KiB in-memory slice boundary
    // after `skipRows` must NEVER trigger `csv_core`'s hidden `strip_utf8_bom` / silent `[]`.
    let in_mem_src = r#"
        import { parseRows, parseRecords } from "submilli:csv";
        function main(): void {
            for (const padLen of [65532, 65533, 65534, 65535, 65536]) {
                const input = "x".repeat(padLen) + "\n\uFEFFa,b\n1,2\n";
                const rows = parseRows(input, { skipRows: 1 });
                assert(rows.length === 2, "padLen=" + padLen.toString() + " must not truncate to []");
                assert(rows[0][0] === "\uFEFFa" && rows[0][1] === "b", "BOM after skipRows preserved");
                assert(rows[1][0] === "1" && rows[1][1] === "2", "data row intact");
            }

            // Double BOM: only the first leading BOM is stripped; the second is preserved.
            const dbl = parseRows("\uFEFF\uFEFFa,b\n1,2\n");
            assert(dbl.length === 2 && dbl[0][0] === "\uFEFFa" && dbl[1][1] === "2", "double BOM strips once");
            const dblRec = parseRecords("\uFEFF\uFEFFa,b\n1,2\n");
            assert(dblRec.length === 1 && dblRec[0]["\uFEFFa"] === "1" && dblRec[0]["b"] === "2", "double BOM records");

            // Standalone BOM is empty CSV.
            assert(parseRows("\uFEFF").length === 0, "standalone BOM parseRows");
            assert(parseRecords("\uFEFF").length === 0, "standalone BOM parseRecords");
        }
    "#;
    run(in_mem_src).await;

    // 2. VFS 256 KiB boundary: `\n\uFEFF` landing right at 262,144 AND partial BOM byte files.
    let dir = tempfile::tempdir().unwrap();
    // Case A: 262,140 'x' + '\n' + 3-byte BOM ends at 262,144 (exact chunk boundary after BOM!).
    let mut b_end = vec![b'x'; 262_140];
    b_end.push(b'\n');
    b_end.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    b_end.extend_from_slice(b"a,b\n1,2\n");
    std::fs::write(dir.path().join("bom_end_256k.csv"), &b_end).unwrap();

    // Case B: 262,143 'x' + '\n' = 262,144, so BOM starts at byte 0 of chunk 2!
    let mut b_start = vec![b'x'; 262_143];
    b_start.push(b'\n');
    b_start.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    b_start.extend_from_slice(b"a,b\n3,4\n");
    std::fs::write(dir.path().join("bom_start_256k.csv"), &b_start).unwrap();

    // Partial BOM prefixes (< 3 bytes or mismatched 2nd/3rd byte) must flush lossily, not vanish.
    std::fs::write(dir.path().join("partial1.csv"), b"\xEFa,b\n").unwrap();
    std::fs::write(dir.path().join("partial2.csv"), b"\xEF\xBBa,b\n").unwrap();
    std::fs::write(dir.path().join("only1.csv"), b"\xEF").unwrap();
    std::fs::write(dir.path().join("only2.csv"), b"\xEF\xBB").unwrap();
    std::fs::write(dir.path().join("only_bom.csv"), b"\xEF\xBB\xBF").unwrap();

    let vfs_src = r#"
        import { readRows } from "submilli:csv";
        function main(): void {
            const r1 = readRows("/bom_end_256k.csv", { skipRows: 1 });
            assert(r1.length === 2 && r1[0][0] === "\uFEFFa" && r1[1][1] === "2", "bom_end_256k");
            const r2 = readRows("/bom_start_256k.csv", { skipRows: 1 });
            assert(r2.length === 2 && r2[0][0] === "\uFEFFa" && r2[1][1] === "4", "bom_start_256k");

            const p1 = readRows("/partial1.csv");
            assert(p1.length === 1 && p1[0][0] === "\uFFFDa" && p1[0][1] === "b", "partial 1-byte BOM mismatch");
            const p2 = readRows("/partial2.csv");
            assert(p2.length === 1 && p2[0][0] === "\uFFFDa" && p2[0][1] === "b", "partial 2-byte BOM mismatch");
            const o1 = readRows("/only1.csv");
            assert(o1.length === 1 && o1[0][0] === "\uFFFD", "1-byte 0xEF EOF");
            const o2 = readRows("/only2.csv");
            assert(o2.length === 1 && o2[0][0] === "\uFFFD", "2-byte 0xEF 0xBB EOF");
            assert(readRows("/only_bom.csv").length === 0, "standalone BOM file");
        }
    "#;
    let (_, _, live) = run_with_data(
        vfs_src,
        StoreData::with_vfs(
            "csv-bom".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("bom vfs tests");
    assert_eq!(live, 0);
}

#[tokio::test]
async fn skip_rows_crlf_and_4byte_utf8_split_across_chunk_boundaries() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Genuine CRLF split across byte 262,143 (`\r`) and 262,144 (`\n`) during `skipRows: 1`.
    let mut crlf_split = vec![b'p'; 262_143];
    crlf_split.push(b'\r'); // byte 262,143 (last byte of chunk 1)
    crlf_split.push(b'\n'); // byte 262,144 (first byte of chunk 2)
    crlf_split.extend_from_slice(b"h1,h2\nval1,val2\n");
    std::fs::write(dir.path().join("crlf_split.csv"), &crlf_split).unwrap();

    // 2. 4-byte UTF-8 (`😀`, F0 9F 98 80) straddling byte 262,144 (2 bytes in chunk 1, 2 in chunk 2).
    let mut emoji_256k = Vec::new();
    emoji_256k.extend_from_slice(b"id,mood\n1,");
    let pad = 262_142usize.saturating_sub(emoji_256k.len());
    emoji_256k.extend(std::iter::repeat_n(b'a', pad));
    emoji_256k.extend_from_slice("😀ok\n".as_bytes());
    std::fs::write(dir.path().join("emoji_256k.csv"), &emoji_256k).unwrap();

    let source = r#"
        import { parseRows, readRows, readRecords } from "submilli:csv";
        function main(): void {
            const crlfRows = readRows("/crlf_split.csv", { skipRows: 1 });
            assert(crlfRows.length === 2, "CRLF split across 256 KiB skipRows");
            assert(crlfRows[0][0] === "h1" && crlfRows[1][1] === "val2", "CRLF split fields intact");
            const crlfRecs = readRecords("/crlf_split.csv", { skipRows: 1 });
            assert(crlfRecs.length === 1 && crlfRecs[0]["h1"] === "val1" && crlfRecs[0]["h2"] === "val2", "CRLF split records");

            const e256 = readRecords("/emoji_256k.csv");
            assert(e256.length === 1 && e256[0]["mood"].endsWith("😀ok"), "4-byte emoji across 256 KiB boundary");

            // 4-byte UTF-8 (`😀`) straddling the 64 KiB in-memory parse slice boundary.
            const inMemEmoji = "id,mood\n1," + "a".repeat(65536 - 12) + "😀ok\n";
            const e64 = parseRows(inMemEmoji);
            assert(e64.length === 2 && e64[1][1].endsWith("😀ok"), "4-byte emoji across 64 KiB boundary");
        }
    "#;
    let (_, _, live) = run_with_data(
        source,
        StoreData::with_vfs(
            "csv-split".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("split boundary tests");
    assert_eq!(live, 0);
}

#[tokio::test]
async fn edge_cases_quotes_bare_cr_nul_surrogates_safe_int_columns_and_traversal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ok.csv"), "a,b,a\n1,2,3\n4,5,6\n").unwrap();

    let source = r#"
        import { parseRows, parseRecords, readRows, readRecords, stringify } from "submilli:csv";
        function expectRange(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e: RangeError) { ok = true; }
            assert(ok, "expected RangeError: " + label);
        }
        function expectType(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e: TypeError) { ok = true; }
            assert(ok, "expected TypeError: " + label);
        }
        function expectError(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e) { ok = true; }
            assert(ok, "expected Error: " + label);
        }
        function main(): void {
            // Trailing commas preserve empty trailing field
            const trailing = parseRows("a,b,\n1,2,\n");
            assert(trailing[0].length === 3 && trailing[0][2] === "", "trailing comma header");
            assert(trailing[1].length === 3 && trailing[1][2] === "", "trailing comma row");

            // Bare CR line endings (Terminator::CRLF handles \r, \n, and \r\n)
            const bareCr = parseRows("a,b\r1,2\r3,4\r");
            assert(bareCr.length === 3 && bareCr[2][1] === "4", "bare CR endings");

            // Unclosed quote at EOF is tolerated without panicking (RFC 4180 lenient csv_core)
            const unclosed = parseRows("a,b\n\"hello,world");
            assert(unclosed.length === 2 && unclosed[1][0] === "hello,world", "unclosed quote at EOF");

            // Embedded NUL byte survives roundtrip
            const nulCsv = stringify([["k", "v"], ["x", "a\0b"]]);
            const nulBack = parseRows(nulCsv);
            assert(nulBack[1][1] === "a\0b", "NUL byte roundtrip");

            // Lone UTF-16 surrogate does not panic (replaced with U+FFFD when transcoded to UTF-8)
            const lone = String.fromCharCode(0xD800);
            const loneRows = parseRows("a\n" + lone + "\n");
            assert(loneRows.length === 2 && loneRows[1][0] === "\uFFFD", "lone surrogate safe");

            // MAX_SAFE_INTEGER accepted; MAX_SAFE_INTEGER + 1 rejected with RangeError
            assert(parseRows("a\n1\n", { offset: 9007199254740991 }).length === 0, "MAX_SAFE_INTEGER offset");
            assert(parseRows("a\n1\n", { limit: 9007199254740991 }).length === 2, "MAX_SAFE_INTEGER limit");
            expectRange(() => { parseRows("a\n1\n", { offset: 9007199254740992 }); }, "MAX_SAFE_INTEGER + 1 offset");
            expectRange(() => { parseRows("a\n1\n", { limit: 9007199254740992 }); }, "MAX_SAFE_INTEGER + 1 limit");

            // columns option cap (> 16,384 throws RangeError)
            const tooManyCols: string[] = [];
            for (let i = 0; i < 16385; i++) { tooManyCols.push("c" + i.toString()); }
            expectRange(() => { parseRecords("c0\n1\n", { columns: tooManyCols }); }, "columns > 16384");

            // Duplicate headers + columns projection picks last-column-wins
            const dupProj = readRecords("/ok.csv", { columns: ["a"] });
            assert(dupProj.length === 2 && dupProj[0]["a"] === "3" && dupProj[1]["a"] === "6", "dup header + columns");

            // readRows / readRecords with limit: 0
            assert(readRows("/ok.csv", { limit: 0 }).length === 0, "readRows limit 0");
            assert(readRecords("/ok.csv", { limit: 0, columns: ["a"] }).length === 0, "readRecords limit 0 valid col");
            expectType(() => { readRecords("/ok.csv", { limit: 0, columns: ["missing"] }); }, "readRecords limit 0 missing col");

            // Path traversal `../` refused
            expectError(() => { readRows("/../etc/passwd"); }, "readRows traversal");
            expectError(() => { readRecords("/../etc/passwd"); }, "readRecords traversal");
        }
    "#;
    let (_, _, live) = run_with_data(
        source,
        StoreData::with_vfs(
            "csv-edges".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("edge cases");
    assert_eq!(live, 0);
}

#[tokio::test]
async fn stringify_cumulative_ceiling_quote_expansion_and_tenant_limits_recovery() {
    // 1. Cumulative ceiling + quote-doubling expansion throw catchable RangeError (NOT MemoryExhausted).
    let mut cap_data = StoreData::with_vfs("csv-str-cap".into(), Vfs::tempdir().expect("tempdir"));
    cap_data.fs_max_read_size = 512;
    let str_cap_src = r#"
        import { stringify } from "submilli:csv";
        function expectRange(fn: () => void, label: string): void {
            let ok = false;
            try { fn(); } catch (e: RangeError) { ok = true; }
            assert(ok, "expected RangeError: " + label);
        }
        function main(): void {
            // Single cell of 300 double-quotes: raw 300 < 512, but quote-doubling expands to 603 > 512!
            const quotes = "\"".repeat(300);
            expectRange(() => { stringify([[quotes]]); }, "quote-doubling expansion RangeError");

            // Multi-row cumulative output exceeds 512 even though every row is < 100 bytes
            const rows: string[][] = [];
            for (let i = 0; i < 10; i++) { rows.push(["x".repeat(60)]); }
            expectRange(() => { stringify(rows); }, "cumulative multi-row RangeError");
        }
    "#;
    let (_, _, live) = run_with_data(str_cap_src, cap_data)
        .await
        .expect("stringify cumulative cap");
    assert_eq!(live, 0);

    // 2. Tight TenantLimits triggers uncatchable MemoryExhausted mid-parse and mid-stringify,
    // refunds all HostBytes (0 leaked), and a subsequent normal run stays healthy.
    let oom_cases = [
        (
            "parseRows OOM",
            r#"
                import { parseRows } from "submilli:csv";
                function main(): number {
                    let text = "a,b\n";
                    const chunk = "12345678901234567890,abcdefghijabcdefghij\n".repeat(400);
                    for (let i = 0; i < 160; i++) { text += chunk; }
                    try {
                        return parseRows(text).length;
                    } catch (e) {
                        return -1; // MemoryExhausted must NOT be catchable
                    }
                }
            "#,
        ),
        (
            "stringify quote-expansion OOM",
            r#"
                import { stringify } from "submilli:csv";
                function main(): number {
                    const cell = "\"".repeat(20000);
                    const rows: string[][] = [];
                    for (let i = 0; i < 120; i++) { rows.push([cell]); }
                    try {
                        return stringify(rows).length;
                    } catch (e) {
                        return -1; // MemoryExhausted must NOT be catchable
                    }
                }
            "#,
        ),
    ];
    for (label, src) in oom_cases {
        let compiled = compile_script(src, "csv_oom.ts", crate::FileId(0), &[], &[])
            .expect("compile oom case");
        let cap = 3 * 1024 * 1024;
        let cfg = RuntimeConfig {
            max_store_bytes: cap,
            ..RuntimeConfig::default()
        };
        let engine = cfg.engine().expect("engine");
        let mut store = cfg
            .store_async(
                &engine,
                StoreData::with_vfs_and_cap(
                    "csv-oom".into(),
                    Vfs::tempdir().expect("tempdir"),
                    cap,
                ),
            )
            .expect("store");
        crate::runtime::limits::install_tenant_limits(&mut store);
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("tight TenantLimits must fail with MemoryExhausted");
        assert!(
            crate::runtime::limits::is_memory_exhausted(&err),
            "{label}: expected MemoryExhausted, got: {err:#}"
        );
        assert_eq!(
            store.data().tenant_limits.host_attached_bytes(),
            0,
            "{label}: HostBytes must be fully refunded after MemoryExhausted trap"
        );
    }

    // Subsequent healthy run after OOM recovery
    let ok_out = run(r#"
        import { parseRows } from "submilli:csv";
        function main(): string { return parseRows("a,b\n1,2\n")[1][1]; }
    "#)
    .await;
    assert_eq!(ok_out.as_deref(), Some("2"));
}

#[tokio::test]
async fn durable_replay_preserves_recorded_error_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let history = Arc::new(MemoryHistory::default());

    let source = r#"
        import { readRows } from "submilli:csv";
        function main(): string {
            try {
                readRows("/will_appear_later.csv");
                return "unexpected_ok";
            } catch (e: Error) {
                return "caught_err";
            }
        }
    "#;

    // Live run: file does not exist -> error outcome recorded.
    let mut live_data = StoreData::with_vfs(
        "csv-err-live".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    live_data.effects = Some(history.clone());
    let (live_out, _, live_bytes) = run_with_data(source, live_data).await.expect("live err");
    assert_eq!(live_bytes, 0);
    assert_eq!(live_out.as_deref(), Some("caught_err"));
    assert_eq!(history.recorded_len(), 1);

    // Create the file on disk before replay; replay MUST still return the recorded error!
    std::fs::write(dir.path().join("will_appear_later.csv"), "a,b\n1,2\n").unwrap();
    history.replay();

    let mut replay_data = StoreData::with_vfs(
        "csv-err-replay".into(),
        Vfs::external(dir.path().to_path_buf()).unwrap(),
    );
    replay_data.effects = Some(history.clone());
    let (replay_out, _, replay_bytes) = run_with_data(source, replay_data)
        .await
        .expect("replay err");
    assert_eq!(replay_bytes, 0);
    assert_eq!(replay_out.as_deref(), Some("caught_err"));
}

#[tokio::test]
async fn string_interner_reader_started_header_cap_and_single_row_stringify_cap() {
    // 1. StringInterner threshold (31 vs 32 rows), >4,096 distinct keys (bucket collisions/evictions),
    // exact 64-byte vs 65-byte UTF-8 strings, empty strings, and 4-byte emoji surrogate pairs.
    let interner_src = r#"
        import { parseRows, parseRecords } from "submilli:csv";
        function main(): void {
            const s64 = "a".repeat(64);
            const s65 = "b".repeat(65);
            const emoji64 = "😀".repeat(16); // 64 UTF-8 bytes, 32 UTF-16 code units

            // Below threshold (31 rows) and at threshold (32 rows)
            for (const count of [31, 32]) {
                let text = "";
                for (let i = 0; i < count; i++) {
                    text += s64 + "," + s65 + ",," + emoji64 + ",k" + i.toString() + "\n";
                }
                const rows = parseRows(text);
                assert(rows.length === count, "interner threshold count");
                for (let i = 0; i < count; i++) {
                    assert(rows[i][0] === s64, "64B exact");
                    assert(rows[i][1] === s65, "65B uninterned");
                    assert(rows[i][2] === "", "empty string");
                    assert(rows[i][3] === emoji64, "4-byte emoji 64B");
                    assert(rows[i][4] === "k" + i.toString(), "unique key");
                }
            }

            // >4,096 distinct keys forcing direct-mapped slot collisions and evictions
            let big = "k,v,tag\n";
            for (let i = 0; i < 5000; i++) {
                const key = "key_" + i.toString();
                const val = (i % 2 === 0) ? s64 : (i % 3 === 0 ? s65 : emoji64);
                const tag = (i % 5 === 0) ? "" : "cat_" + (i % 17).toString();
                big += key + "," + val + "," + tag + "\n";
            }
            const recs = parseRecords(big);
            assert(recs.length === 5000, "5000 records");
            for (let i = 0; i < 5000; i++) {
                assert(recs[i]["k"] === "key_" + i.toString(), "evicted/collided key exact");
                const expectedVal = (i % 2 === 0) ? s64 : (i % 3 === 0 ? s65 : emoji64);
                assert(recs[i]["v"] === expectedVal, "val exact at " + i.toString());
                const expectedTag = (i % 5 === 0) ? "" : "cat_" + (i % 17).toString();
                assert(recs[i]["tag"] === expectedTag, "tag exact at " + i.toString());
            }

            // 2. reader_started byte-0 edge cases: quote, comma, bare comma, CRLF/LF, double BOM alone
            const q0 = parseRows("\"hello,world\",b\n1,2\n");
            assert(q0.length === 2 && q0[0][0] === "hello,world" && q0[0][1] === "b", "quote at byte 0");

            const c0 = parseRows(",b\n1,2\n");
            assert(c0.length === 2 && c0[0].length === 2 && c0[0][0] === "" && c0[0][1] === "b", "comma at byte 0");

            const bareComma = parseRows(",");
            assert(bareComma.length === 1 && bareComma[0].length === 2 && bareComma[0][0] === "" && bareComma[0][1] === "", "bare comma");

            const crlf0 = parseRows("\r\na,b\r\n1,2\r\n");
            assert(crlf0.length === 2 && crlf0[0][0] === "a" && crlf0[1][1] === "2", "leading CRLF skipped");

            const lf0 = parseRows("\na,b\n1,2\n");
            assert(lf0.length === 2 && lf0[0][0] === "a" && lf0[1][1] === "2", "leading LF skipped");

            const dblBomAlone = parseRows("\uFEFF\uFEFF");
            assert(dblBomAlone.length === 1 && dblBomAlone[0].length === 1 && dblBomAlone[0][0] === "\uFEFF", "standalone double BOM preserves second BOM");
        }
    "#;
    run(interner_src).await;

    // 3. Header column cap: 16,384 columns accepted vs 16,385 columns rejected with RangeError.
    let dir = tempfile::tempdir().unwrap();
    let header_16384 = (0..16_384usize)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(",")
        + "\n";
    let header_16385 = format!("{},c16384\n", header_16384.trim_end());
    std::fs::write(dir.path().join("h16384.csv"), &header_16384).unwrap();
    std::fs::write(dir.path().join("h16385.csv"), &header_16385).unwrap();

    let header_cap_src = r#"
        import { readRecords } from "submilli:csv";
        function main(): void {
            // 16,384 header columns (header-only) accepted
            const ok = readRecords("/h16384.csv");
            assert(ok.length === 0, "16,384 header columns accepted");

            // 16,385 header columns throws catchable RangeError
            let caught = false;
            try {
                readRecords("/h16385.csv");
            } catch (e: RangeError) {
                caught = true;
            }
            assert(caught, "16,385 header columns must throw RangeError");
        }
    "#;
    let (_, _, live) = run_with_data(
        header_cap_src,
        StoreData::with_vfs(
            "csv-header-cap".into(),
            Vfs::external(dir.path().to_path_buf()).unwrap(),
        ),
    )
    .await
    .expect("header cap test");
    assert_eq!(live, 0);

    // 4. stringify single-row > 8 KiB under tight TenantLimits verifies BoundedVecWriter
    // respects admitted_cap and refunds all HostBytes cleanly on MemoryExhausted.
    let single_row_oom_src = r#"
        import { stringify } from "submilli:csv";
        function main(): number {
            // Single 700 KB quoted row (> 8 KiB csv::Writer internal buffer) expands to ~1.4 MB
            const huge = "\"".repeat(700000);
            try {
                return stringify([[huge]]).length;
            } catch (e) {
                return -1;
            }
        }
    "#;
    let compiled = compile_script(
        single_row_oom_src,
        "csv_str_row_oom.ts",
        crate::FileId(0),
        &[],
        &[],
    )
    .expect("compile");
    let cap = 3 * 1024 * 1024;
    let cfg = RuntimeConfig {
        max_store_bytes: cap,
        ..RuntimeConfig::default()
    };
    let engine = cfg.engine().expect("engine");
    let mut store = cfg
        .store_async(
            &engine,
            StoreData::with_vfs_and_cap(
                "csv-str-row-oom".into(),
                Vfs::tempdir().expect("tempdir"),
                cap,
            ),
        )
        .expect("store");
    crate::runtime::limits::install_tenant_limits(&mut store);
    let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .expect("install");
    let inst = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("instantiate");
    let err = dispatch_main_async(&mut store, &inst)
        .await
        .expect_err("single-row >8 KiB stringify under tight cap must fail with MemoryExhausted");
    assert!(
        crate::runtime::limits::is_memory_exhausted(&err),
        "expected MemoryExhausted, got: {err:#}"
    );
    assert_eq!(
        store.data().tenant_limits.host_attached_bytes(),
        0,
        "HostBytes refunded after single-row stringify OOM"
    );
}
