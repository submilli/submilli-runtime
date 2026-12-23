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
    // Place a multi-byte UTF-8 character (`€`, 3 bytes) right across the 256 KiB chunk boundary
    // and also test a CRLF `skipRows` line split across the boundary.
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
