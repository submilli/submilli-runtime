//! TypeScript conformance: compare what our typechecker infers against what
//! `tsc` infers for the same program.
//!
//! Every case under `typescript/` is a test from TypeScript's own conformance
//! suite, ported with the mechanical rewrites in `typescript/README.md`, and sits
//! next to two baselines `tsc` wrote for the ported program:
//!
//! - `<case>.types` — the type `tsc` infers at every expression, line by line.
//! - `<case>.errors.txt` — the errors `tsc` reports, when there are any.
//!
//! A case with several `// @filename:` files is checked as one package whose
//! modules are those files; `support/case_files.rs` splits it so every position
//! stays where it is in the case.
//!
//! The runner typechecks the case, pairs each baseline entry with the expression
//! of the same text on the same line, and writes every place the two disagree to
//! `<case>.divergences`. That file is committed: the test fails when the current
//! divergences differ from it, in either direction, so a fixed divergence and a
//! new one both show up in review. `UPDATE_TYPESCRIPT_EXPECTED=1` rewrites it.
//!
//! Suite execution requires `SUBMILLI_TEST_NIGHTLY_ONLY=1`; filters and update
//! settings alone do not opt in. `SUBMILLI_FULL_TEST` does not enable this suite.
//!
//! Each divergence is explained in the case's `<case>.triage`, or listed in
//! `unexplained.txt` until it is; `support/triage.rs` has the rules.

#[path = "support/conformance_gate.rs"]
mod conformance_gate;

#[path = "support/case_selection.rs"]
mod case_selection;

#[path = "support/case_errors.rs"]
mod case_errors;
#[path = "support/case_files.rs"]
mod case_files;
#[path = "support/triage.rs"]
mod triage;
#[path = "support/type_compare.rs"]
mod type_compare;
#[path = "support/typed_reachability.rs"]
mod typed_reachability;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use interpreter::{
    ExprId, PostfixTarget, Span, StmtId, Type, TypedAst, TypedExprKind, TypedStmtKind,
};
use type_compare::{
    ComparableType, collapse_whitespace, contains_error_type, is_error_recovery_match,
    is_identifier, is_literal, same_contract_type, same_contract_type_or_slot, same_type_text,
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// The files that belong to a case, beside its `.ts`.
const CASE_FILE_SUFFIXES: &[&str] = &[".types", ".errors.txt", ".divergences", ".triage"];

/// The divergences not yet explained, beside the cases.
const UNEXPLAINED: &str = "unexplained.txt";

#[test]
fn typescript_baselines() {
    if !conformance_gate::requested() {
        eprintln!("typescript: skipped; set SUBMILLI_TEST_NIGHTLY_ONLY=1 to run");
        return;
    }
    let root = Path::new(ROOT).join("typescript");
    let update = std::env::var("UPDATE_TYPESCRIPT_EXPECTED").is_ok_and(|v| v != "0");
    let mut failures = orphaned_case_files(&root, update);
    let unexplained_path = root.join(UNEXPLAINED);
    let listed = triage::Unexplained::read(&unexplained_path)
        .unwrap_or_else(|e| panic!("{}: {e}", rel(&unexplained_path)));
    let mut unexplained = listed.clone();
    let ported = newly_ported_cases();

    let cases = find_cases(&root);
    let mut totals = Totals::default();
    let mut checks = String::new();
    for case in &cases {
        match compare_case(case) {
            Ok(report) => {
                totals.add(&report);
                checks.push_str(&report.render_checks(&rel(case)));
                failures.extend(check_divergences(case, &report, update));
                let name = suite_path(&root, case);
                let allow_new = update && ported.contains(&name);
                failures.extend(check_triage(
                    case,
                    &name,
                    &report,
                    &mut unexplained,
                    update,
                    allow_new,
                ));
            }
            Err(message) => failures.push(format!("--- {} ---\n{message}", rel(case))),
        }
    }
    failures.extend(unexplained_without_case(&root, &mut unexplained, update));
    if update && unexplained != listed {
        unexplained.write(&unexplained_path);
    }

    if let Ok(path) = std::env::var("TYPESCRIPT_CHECKS_OUT") {
        fs::write(&path, checks).unwrap_or_else(|e| panic!("write {path}: {e}"));
    }
    eprintln!(
        "typescript: {} case(s); {} of {} tsc types compared, {} differ; \
         {} tsc error line(s) none of ours agrees with, {} error line(s) of ours tsc does not share",
        cases.len(),
        totals.compared,
        totals.baseline_entries,
        totals.type_divergences,
        totals.missed_errors,
        totals.extra_errors,
    );
    assert!(
        failures.is_empty(),
        "\n{} TypeScript conformance failure(s):\n\n{}",
        failures.len(),
        failures.join("\n\n"),
    );
}

/// Every case under `root`, narrowed by `CONFORMANCE_FILTER` when it is set.
fn find_cases(root: &Path) -> Vec<PathBuf> {
    let mut cases = Vec::new();
    collect_files(
        root,
        &mut |p| p.extension().is_some_and(|e| e == "ts"),
        &mut cases,
    );
    cases.sort();
    if let Some(selected) = case_selection::read("TYPESCRIPT_CASES").expect("read selected cases") {
        case_selection::retain(&mut cases, root, &selected).expect("select cases");
    }
    if let Ok(filter) = std::env::var("CONFORMANCE_FILTER") {
        cases.retain(|p| rel(p).contains(&filter));
        assert!(
            !cases.is_empty(),
            "no case matches CONFORMANCE_FILTER={filter}"
        );
    }
    assert!(!cases.is_empty(), "no cases under {}", root.display());
    cases
}

/// A failure when `report` differs from the case's committed `.divergences`;
/// in update mode, the file is rewritten instead.
fn check_divergences(case: &Path, report: &Report, update: bool) -> Option<String> {
    let rendered = report.render();
    let expected_path = case.with_extension("divergences");
    let expected = fs::read_to_string(&expected_path).unwrap_or_default();
    if rendered == expected {
        return None;
    }
    if update {
        fs::write(&expected_path, &rendered)
            .unwrap_or_else(|e| panic!("write {}: {e}", expected_path.display()));
        return None;
    }
    Some(format!(
        "--- {} ---\ndiverges differently from its committed file \
         (rerun with UPDATE_TYPESCRIPT_EXPECTED=1 if the change is intended)\n\
         expected:\n{expected}\nactual:\n{rendered}",
        rel(&expected_path)
    ))
}

/// Failures for a case's divergences that are neither explained in its `.triage` nor
/// listed in `unexplained.txt`, and for explanations and listings gone stale. In update
/// mode, stale listings are dropped, and, when `allow_new`, every divergence the
/// `.triage` doesn't explain is listed.
fn check_triage(
    case: &Path,
    name: &str,
    report: &Report,
    unexplained: &mut triage::Unexplained,
    update: bool,
    allow_new: bool,
) -> Vec<String> {
    let triage_path = case.with_extension("triage");
    let explained = match triage::read_explained(&triage_path) {
        Ok(explained) => explained,
        Err(e) => return vec![format!("--- {} ---\n{e}", rel(&triage_path))],
    };
    let divergent = report.divergent();
    if update {
        let not_explained: BTreeSet<_> = divergent.difference(&explained).copied().collect();
        let listed = if allow_new {
            not_explained
        } else {
            unexplained
                .of_case(name)
                .intersection(&not_explained)
                .copied()
                .collect()
        };
        unexplained.set_case(name, &listed);
    }
    triage::check_case(&divergent, &explained, &unexplained.of_case(name))
        .into_iter()
        .map(|failure| format!("--- {} ---\n{failure}", rel(&triage_path)))
        .collect()
}

/// Listings in `unexplained.txt` of a case that no longer exists; update mode drops
/// them.
fn unexplained_without_case(
    root: &Path,
    unexplained: &mut triage::Unexplained,
    update: bool,
) -> Vec<String> {
    let mut failures = Vec::new();
    for name in unexplained.cases() {
        if root.join(&name).exists() {
            continue;
        }
        if update {
            unexplained.set_case(&name, &BTreeSet::new());
        } else {
            failures.push(format!(
                "--- {UNEXPLAINED} ---\nlists `{name}`, which is not a case: \
                 rerun with UPDATE_TYPESCRIPT_EXPECTED=1 to remove it"
            ));
        }
    }
    failures
}

/// The cases `port-suite.cjs` has just ported, whose divergences update mode may list
/// as unexplained: `TYPESCRIPT_PORTED_CASES` names a file of their paths, one per
/// line, relative to the suite root. Nothing else adds to the list.
fn newly_ported_cases() -> BTreeSet<String> {
    let Ok(path) = std::env::var("TYPESCRIPT_PORTED_CASES") else {
        return BTreeSet::new();
    };
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// A case's path relative to the suite root, as `unexplained.txt` names it.
fn suite_path(root: &Path, case: &Path) -> String {
    case.strip_prefix(root)
        .unwrap_or(case)
        .display()
        .to_string()
}

/// Baselines, `.divergences` and `.triage` left behind by a case that no longer
/// exists. They would otherwise go unnoticed, since cases are found by their `.ts`.
/// Update mode removes the generated ones; a `.triage` is written by hand, so it
/// stays a failure until someone removes it.
fn orphaned_case_files(root: &Path, update: bool) -> Vec<String> {
    let mut files = Vec::new();
    collect_files(root, &mut |p| case_of(p).is_some(), &mut files);
    let mut failures = Vec::new();
    let selected = case_selection::read("TYPESCRIPT_CASES").expect("read selected cases");
    for file in files {
        let Some(case) = case_of(&file) else {
            continue;
        };
        if case.exists()
            || selected
                .as_ref()
                .is_some_and(|selected| !selected.contains(&suite_path(root, &case)))
        {
            continue;
        }
        let generated = !file.extension().is_some_and(|e| e == "triage");
        if update && generated {
            fs::remove_file(&file).unwrap_or_else(|e| panic!("remove {}: {e}", file.display()));
        } else {
            failures.push(format!(
                "--- {} ---\nhas no `.ts` case beside it",
                rel(&file)
            ));
        }
    }
    failures
}

/// The `.ts` a baseline, `.divergences` or `.triage` file belongs to.
fn case_of(file: &Path) -> Option<PathBuf> {
    let name = file.file_name()?.to_str()?;
    let base = CASE_FILE_SUFFIXES
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))?;
    Some(file.with_file_name(format!("{base}.ts")))
}

#[derive(Default)]
struct Totals {
    baseline_entries: usize,
    compared: usize,
    type_divergences: usize,
    missed_errors: usize,
    extra_errors: usize,
}

impl Totals {
    fn add(&mut self, report: &Report) {
        self.baseline_entries += report.baseline_entries;
        self.compared += report.compared.len();
        self.type_divergences += report.type_divergences.len();
        self.missed_errors += report.missed_errors.len();
        self.extra_errors += report.extra_errors.len();
    }
}

/// Everything one case disagrees with `tsc` about.
struct Report {
    baseline_entries: usize,
    /// The `tsc` entries compared.
    compared: Vec<ComparedEntry>,
    /// The lines whose errors were compared: where `tsc` reports one, or where we
    /// report one that could agree.
    error_lines: BTreeSet<usize>,
    type_divergences: Vec<TypeDivergence>,
    /// `tsc`'s errors that none of ours agrees with.
    missed_errors: Vec<MissedError>,
    /// Our errors on lines where `tsc` reports none, or where ours is about syntax
    /// or a feature we lack.
    extra_errors: Vec<ExtraError>,
}

impl Report {
    fn render(&self) -> String {
        let mut out = format!(
            "types: {} of {} tsc entries compared, {} differ\n",
            self.compared.len(),
            self.baseline_entries,
            self.type_divergences.len(),
        );
        for d in &self.type_divergences {
            out.push_str(&format!(
                "\nline {}: {}\n  tsc:  {}\n  ours: {}\n",
                d.line, d.text, d.tsc, d.ours
            ));
        }
        if !self.missed_errors.is_empty() || !self.extra_errors.is_empty() {
            out.push_str("\nerrors:\n");
        }
        for MissedError {
            error: e,
            we_reject,
        } in &self.missed_errors
        {
            let our_note = if *we_reject {
                "we reject the line for another reason"
            } else {
                "we accept"
            };
            out.push_str(&format!(
                "line {}: tsc {}: {} ({our_note})\n",
                e.line, e.code, e.message
            ));
        }
        for e in &self.extra_errors {
            let tsc_note = if e.tsc_rejects {
                "tsc rejects the line for another reason"
            } else {
                "tsc accepts"
            };
            out.push_str(&format!(
                "line {}: ours: {} ({tsc_note})\n",
                e.line, e.message
            ));
        }
        out
    }

    /// Each line that diverges, and how.
    fn divergent(&self) -> BTreeSet<triage::Divergence> {
        let types = self
            .type_divergences
            .iter()
            .map(|d| (d.line, triage::Kind::Type));
        let missed = self
            .missed_errors
            .iter()
            .map(|m| (m.error.line, triage::Kind::Missed));
        let extra = self
            .extra_errors
            .iter()
            .map(|e| (e.line, triage::Kind::Extra));
        types.chain(missed).chain(extra).collect()
    }

    /// Every check the case makes, one per line, for `TYPESCRIPT_CHECKS_OUT`:
    /// `<case>\t<line>\ttype\t<entry text>\t<tsc type>` for a type compared, and
    /// `<case>\t<line>\terror\t\t` for a line whose errors were compared.
    fn render_checks(&self, case: &str) -> String {
        let types = self
            .compared
            .iter()
            .map(|e| format!("{case}\t{}\ttype\t{}\t{}\n", e.line, e.text, e.tsc));
        let errors = self
            .error_lines
            .iter()
            .map(|line| format!("{case}\t{line}\terror\t\t\n"));
        types.chain(errors).collect()
    }
}

/// A `tsc` entry that was compared with ours.
struct ComparedEntry {
    line: usize,
    text: String,
    tsc: String,
}

struct MissedError {
    error: BaselineError,
    /// We report an error on the line too, but ours lacks support, so the two reject
    /// it for different reasons.
    we_reject: bool,
}

struct ExtraError {
    line: usize,
    message: String,
    /// `tsc` reports an error on the line too, but ours lacks support, so the two
    /// reject it for different reasons.
    tsc_rejects: bool,
}

struct TypeDivergence {
    line: usize,
    text: String,
    tsc: String,
    ours: String,
}

/// A `tsc` baseline expression's (whitespace-collapsed) source text and its type text.
struct BaselineEntry {
    text: String,
    ty: String,
}

/// Our expression/binding entry: source text, contract [`Type`], and whether it
/// is an uninitialized `let` or initialized-parameter storage slot whose tree type
/// carries `| undefined` where `tsc` prints `T`.
struct OurEntry {
    text: String,
    ty: Type,
    slot: bool,
}

/// Baseline entries keyed by the 1-based line they start on, in source order.
type BaselineEntriesByLine = BTreeMap<usize, Vec<BaselineEntry>>;

/// Our entries keyed by the 1-based line they start on, in source order.
type OurEntriesByLine = BTreeMap<usize, Vec<OurEntry>>;

fn compare_case(case: &Path) -> Result<Report, String> {
    let source = fs::read_to_string(case).map_err(|e| format!("read: {e}"))?;
    let baseline = read_baseline_types(&case.with_extension("types"), &source)?;
    let (typed, errors) = case_errors::case_errors(&source);
    let ours = entries_by_line(&typed, &source);
    let our_errors = errors_by_line(errors);
    let tsc_errors = read_baseline_errors(case);
    let agreed_lines = agreed_lines(&tsc_errors, &our_errors);
    let our_error_lines: BTreeSet<usize> = our_errors.keys().copied().collect();
    let (compared, type_divergences) = compare_types(
        &baseline,
        &ours,
        &our_error_lines,
        &agreed_lines,
        !tsc_errors.is_empty(),
    );
    let has_syntax_error = tsc_errors.iter().any(BaselineError::is_syntactic);
    let error_lines = tsc_errors
        .iter()
        .filter(|e| !has_syntax_error || e.is_syntactic() || agreed_lines.contains(&e.line))
        .map(|e| e.line)
        .chain(
            our_errors
                .iter()
                .filter(|(_, e)| e.can_agree())
                .map(|(&line, _)| line),
        )
        .collect();
    let (missed_errors, extra_errors) = compare_errors(tsc_errors, &our_errors, &agreed_lines);
    Ok(Report {
        baseline_entries: baseline.values().map(Vec::len).sum(),
        compared,
        error_lines,
        type_divergences,
        missed_errors,
        extra_errors,
    })
}

/// The `tsc` entries compared, with their lines, and those whose type differs from
/// ours.
///
/// Skips a pair where a side's type is its error recovery, which says nothing about
/// inference: ours holding `<error>` on a line where we report an error (or as a
/// placeholder in a program with errors), and `tsc`'s `any` on an agreed error line.
fn compare_types(
    baseline: &BaselineEntriesByLine,
    ours: &OurEntriesByLine,
    our_error_lines: &BTreeSet<usize>,
    agreed_lines: &BTreeSet<usize>,
    tsc_has_errors: bool,
) -> (Vec<ComparedEntry>, Vec<TypeDivergence>) {
    let is_recovery = |line: &usize, tsc_ty: &str, our_ty: &Type, slot: bool| {
        (our_error_lines.contains(line) && contains_error_type(our_ty))
            || (tsc_ty == "any" && agreed_lines.contains(line))
            || (tsc_has_errors && is_error_recovery_match(tsc_ty, our_ty, slot))
    };
    let mut compared = Vec::new();
    let mut divergences = Vec::new();
    for (line, entries) in baseline {
        let ours_on_line = ours.get(line).map_or(&[][..], Vec::as_slice);
        for (text, tsc_types) in group_by_text(entries) {
            if is_literal(text) {
                continue;
            }
            let our_types: Vec<(&Type, bool)> = ours_on_line
                .iter()
                .filter(|entry| entry.text == text)
                .map(|entry| (&entry.ty, entry.slot))
                .collect();
            // Pair occurrences in order only when both sides saw the same number of
            // them; otherwise a declaration name or a rewritten token would shift
            // every pairing after it.
            if our_types.len() != tsc_types.len() {
                continue;
            }
            for (tsc_ty, (our_ty, slot)) in tsc_types.into_iter().zip(our_types) {
                if is_recovery(line, tsc_ty, our_ty, slot) {
                    continue;
                }
                compared.push(ComparedEntry {
                    line: *line,
                    text: text.to_string(),
                    tsc: tsc_ty.to_string(),
                });
                if !same_contract_type_or_slot(text, tsc_ty, our_ty, slot) {
                    divergences.push(TypeDivergence {
                        line: *line,
                        text: text.to_string(),
                        tsc: tsc_ty.to_string(),
                        ours: our_ty.to_string(),
                    });
                }
            }
        }
    }
    (compared, divergences)
}

/// The lines where our error agrees with `tsc`'s: both reject the line, and
/// either our error can agree or one of our errors on that line reports `tsc`'s
/// exact message.
fn agreed_lines(
    tsc_errors: &[BaselineError],
    our_errors: &BTreeMap<usize, LineError>,
) -> BTreeSet<usize> {
    tsc_errors
        .iter()
        .filter(|e| {
            our_errors
                .get(&e.line)
                .is_some_and(|ours| ours.agrees_with(&e.message))
        })
        .map(|e| e.line)
        .collect()
}

/// `tsc`'s errors that none of ours agrees with, and ours that agree with none of
/// `tsc`'s.
///
/// When `tsc` reports a syntax error in a case, a script with a syntax error has
/// no typed tree, so semantic `tsc` errors are not expected (unreported semantic
/// errors are not counted as missed; if a front end does report an agreeing error
/// on that line it still agrees and is not counted as extra).
fn compare_errors(
    tsc_errors: Vec<BaselineError>,
    our_errors: &BTreeMap<usize, LineError>,
    agreed: &BTreeSet<usize>,
) -> (Vec<MissedError>, Vec<ExtraError>) {
    let has_syntax_error = tsc_errors.iter().any(BaselineError::is_syntactic);
    let extra = our_errors
        .iter()
        .filter_map(|(&line, ours)| {
            let tsc_rejects = tsc_errors.iter().any(|e| e.line == line);
            (!agreed.contains(&line)).then(|| ExtraError {
                line,
                message: ours.message.clone(),
                tsc_rejects,
            })
        })
        .collect();
    let missed = tsc_errors
        .into_iter()
        .filter(|e| !agreed.contains(&e.line))
        .filter(|e| !has_syntax_error || e.is_syntactic())
        .map(|error| MissedError {
            we_reject: our_errors.contains_key(&error.line),
            error,
        })
        .collect();
    (missed, extra)
}

/// Our type for every expression and every name a declaration or assignment
/// binds.
fn entries_by_line(typed: &TypedAst, source: &str) -> OurEntriesByLine {
    let reachable = typed_reachability::Reachable::collect(typed);
    let mut slots = uninitialized_slots(typed);
    slots.extend(initialized_parameters(typed));
    let expressions = (0..typed.exprs_len()).filter_map(|i| {
        let id = ExprId(u32::try_from(i).expect("expr ids fit in u32"));
        // Incoming ABI reads initialize parameters; they are not authored reads.
        if typed.parameter_inputs.contains(&id) {
            return None;
        }
        let e = typed.try_expr(id).unwrap();
        let text = span_text(source, e.span)?;
        let retained = reachable.expressions.contains(&id);
        // Pieces the lowering writes at a construct's span (such as a `Narrowed`'s
        // same-span slot load, a held chain's ternary, a synthesized literal,
        // an implicit string conversion, a union-call-signature cast, or a
        // tagged template's strings object) are not authored expressions.
        if reachable.inner.contains(&id)
            || is_synthesized_literal(&e.kind, text)
            || matches!(e.kind, TypedExprKind::TemplateObject { .. })
        {
            return None;
        }
        let claim = if retained && is_semantic_reference_cast(typed, e, text) {
            Claim::SemanticReference(i)
        } else {
            Claim::of(&e.kind, i, text, retained)
        };
        // A read the typechecker widened where it may find no value has its
        // written type, as tsc reports it.
        let mut ty = typed.written_type(id).unwrap().clone();
        if reachable.held_chain_steps.contains(&id) && !matches!(ty.peel(), Type::Error) {
            ty = Type::union(vec![ty, Type::Undefined]);
        }
        Some((e.span, text, claim, ty))
    });
    let names = bindings(typed, &reachable)
        .into_iter()
        .filter_map(|(span, ty, retained)| {
            Some((span, span_text(source, span)?, Claim::Binding(retained), ty))
        });
    let assignments = assignment_statements(typed, &reachable)
        .into_iter()
        .filter_map(|(span, ty)| Some((span, span_text(source, span)?, Claim::AssignedValue, ty)));
    let mut nodes: Vec<(Span, &str, Claim, Type)> =
        expressions.chain(names).chain(assignments).collect();
    nodes.sort_by_key(|(span, _, claim, _)| (span.start, Reverse(span.end), Reverse(*claim)));
    nodes.dedup_by(|a, b| a.0.start == b.0.start && a.0.end == b.0.end);

    let mut by_line = OurEntriesByLine::new();
    for (span, text, _, ty) in nodes {
        by_line
            .entry(line_of(source, span.start as usize))
            .or_default()
            .push(OurEntry {
                text: collapse_whitespace(text),
                ty,
                slot: slots.contains(&span),
            });
    }
    by_line
}

/// A synthesized `undefined` placeholder (such as a default parameter's or
/// optional field's initializer) at a span whose text is not `undefined`.
/// Other literals (numbers/strings/booleans) may be constant-folded authored
/// reads of `static readonly` fields, so they are kept unless marked `inner`
/// by [`typed_reachability`].
fn is_synthesized_literal(kind: &TypedExprKind, text: &str) -> bool {
    matches!(kind, TypedExprKind::Undefined) && text != "undefined"
}

/// A source identifier may lower to a cast around its wider ABI storage read.
/// The outer type is the source-level type; the inner LocalRef only loads the slot.
fn is_semantic_reference_cast(
    typed: &TypedAst,
    expression: &interpreter::TypedExpr,
    text: &str,
) -> bool {
    if !is_identifier(text) {
        return false;
    }
    let TypedExprKind::Cast {
        value, check: None, ..
    } = &expression.kind
    else {
        return false;
    };
    let mut value = *value;
    for _ in 0..typed.exprs_len() {
        let Ok(inner) = typed.try_expr(value) else {
            return false;
        };
        if inner.span != expression.span {
            return false;
        }
        match &inner.kind {
            TypedExprKind::LocalRef { .. } | TypedExprKind::LocalNarrowRef { .. } => return true,
            TypedExprKind::Cast {
                value: next,
                check: None,
                ..
            } => {
                value = *next;
            }
            _ => return false,
        }
    }
    false
}

/// Which of the nodes sharing a span is the one the source wrote; the greatest
/// wins. Within a category, prefer retained nodes over abandoned inference
/// retries. Keep unreachable candidates as a fallback for source expressions
/// erased by constant folding.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Claim {
    /// A variable reference whose span is not a name: a narrowed property path,
    /// static field read, or closure capture. Lower priority than an assignment
    /// statement or authored expression at the same span, but still kept when
    /// it is the only node at that span.
    SynthesizedReference,
    /// An assignment written as a statement, such as a `for` update, which
    /// `tsc` types as an expression by its value.
    AssignedValue,
    /// Any other expression. The last one created at a span is the construct
    /// itself, created after the pieces synthesized for it.
    Expression(bool, usize),
    /// A variable reference at a name. The first one created is the read the
    /// source wrote; a narrowed copy comes after it.
    Reference(bool, Reverse<usize>),
    /// A retained source read that narrows the storage slot through a same-span cast.
    /// Prefer its outermost semantic type over the synthesized raw storage reference.
    SemanticReference(usize),
    /// A declared or assigned name, typed by what the binding holds.
    Binding(bool),
}

impl Claim {
    fn of(kind: &TypedExprKind, index: usize, text: &str, retained: bool) -> Self {
        let is_reference = matches!(
            kind,
            TypedExprKind::LocalRef { .. }
                | TypedExprKind::LocalNarrowRef { .. }
                | TypedExprKind::GlobalRef { .. }
                | TypedExprKind::FunctionRef { .. }
        );
        match (is_reference, is_identifier(text)) {
            (true, true) => Claim::Reference(retained, Reverse(index)),
            (true, false) => Claim::SynthesizedReference,
            (false, _) => Claim::Expression(retained, index),
        }
    }
}

/// Spans of parameters initialized by defaults whose slot holds `T | undefined`.
fn initialized_parameters(typed: &TypedAst) -> BTreeSet<Span> {
    typed
        .parameter_initializations
        .iter()
        .filter_map(|&id| match &typed.try_stmt(id).ok()?.kind {
            TypedStmtKind::AssignLocal { ident, .. } => Some(ident.span),
            _ => None,
        })
        .collect()
}

/// Spans of uninitialized `let` declarations and their assignments: the storage
/// slot holds `undefined` until first written (`T | undefined`), whereas `tsc`
/// types the binding `T`.
fn uninitialized_slots(typed: &TypedAst) -> BTreeSet<Span> {
    let statements = || {
        (0..typed.stmts_len()).filter_map(|i| typed.try_stmt(StmtId(u32::try_from(i).ok()?)).ok())
    };
    let synthesized_undefined = |value: &ExprId, at: Span| {
        typed
            .try_expr(*value)
            .is_ok_and(|e| matches!(e.kind, TypedExprKind::Undefined) && e.span == at)
    };
    let mut declared: BTreeSet<(String, Type)> = BTreeSet::new();
    let mut spans = BTreeSet::new();
    for statement in statements() {
        match &statement.kind {
            TypedStmtKind::Let {
                name, ty, value, ..
            }
            | TypedStmtKind::AssignLocal {
                ident: name,
                target_ty: ty,
                value,
                ..
            }
            | TypedStmtKind::AssignGlobal {
                ident: name,
                target_ty: ty,
                value,
                ..
            } if synthesized_undefined(value, name.span) => {
                declared.insert((name.name.clone(), ty.clone()));
                spans.insert(name.span);
            }
            _ => {}
        }
    }
    for statement in statements() {
        if let TypedStmtKind::AssignLocal {
            ident, target_ty, ..
        }
        | TypedStmtKind::AssignGlobal {
            ident, target_ty, ..
        } = &statement.kind
            && declared.contains(&(ident.name.clone(), target_ty.clone()))
        {
            spans.insert(ident.span);
        }
    }
    for global in &typed.globals {
        if declared.contains(&(global.name.name.clone(), global.ty.clone())) {
            spans.insert(global.name.span);
        }
    }
    spans
}

/// Each name a declaration or assignment binds, with the binding's type. `tsc`
/// types an assignment's target, like a declaration's name, by what the binding
/// holds, not by the value being assigned.
fn bindings(
    typed: &TypedAst,
    reachable: &typed_reachability::Reachable,
) -> Vec<(Span, Type, bool)> {
    let mut out: Vec<(Span, Type, bool)> = typed
        .globals
        .iter()
        .filter(|g| !g.name.name.starts_with('#'))
        .map(|g| (g.name.span, g.ty.clone(), true))
        .collect();
    for i in 0..typed.stmts_len() {
        let id = StmtId(u32::try_from(i).expect("stmt ids fit in u32"));
        let retained = reachable.statements.contains(&id);
        if typed.parameter_initializations.contains(&id)
            && matches!(
                &typed.try_stmt(id).unwrap().kind,
                TypedStmtKind::AssignLocal { value, .. }
                    if typed.parameter_inputs.contains(value)
            )
        {
            // A required/optional parameter's identity copy only establishes its
            // runtime initialization state. Keep real defaults and pattern bindings.
            continue;
        }
        match &typed.try_stmt(id).unwrap().kind {
            // A `#` name is one the compiler made up; it binds nothing the source wrote.
            TypedStmtKind::Let { name, .. }
            | TypedStmtKind::Const { name, .. }
            | TypedStmtKind::ForOf { name, .. }
                if name.name.starts_with('#') => {}
            TypedStmtKind::AssignLocal { ident, .. }
            | TypedStmtKind::AssignGlobal { ident, .. }
                if ident.name.starts_with('#') => {}
            TypedStmtKind::Let { name, ty, .. } | TypedStmtKind::Const { name, ty, .. } => {
                out.push((
                    name.span,
                    typed.written_binding_type(name.span, ty),
                    retained,
                ));
            }
            TypedStmtKind::ForOf {
                name, element_ty, ..
            } => out.push((name.span, element_ty.clone(), retained)),
            TypedStmtKind::AssignLocal {
                ident, target_ty, ..
            }
            | TypedStmtKind::AssignGlobal {
                ident, target_ty, ..
            } => out.push((
                ident.span,
                typed.written_binding_type(ident.span, target_ty),
                retained,
            )),
            _ => {}
        }
    }
    // Emit parameters after their initialization statements so a defaulted
    // parameter prefers its initialized binding type (`T`) over its caller ABI
    // type (`T | undefined`).
    for function in &typed.functions {
        out.extend(
            function
                .params
                .iter()
                .map(|p| (p.name.span, p.ty.clone(), true)),
        );
    }
    out.extend(postfix_operands(typed, reachable));
    for (span, ty, _) in &mut out {
        if let Some(authored) =
            typed
                .authored_parameter_types
                .get(&(span.file.0, span.start, span.end))
        {
            *ty = authored.clone();
        }
    }
    out
}

/// The binding a postfix `++`/`--` updates, at the narrowed type it reads the
/// binding at. The target itself records the declared type it writes back.
fn postfix_operands(
    typed: &TypedAst,
    reachable: &typed_reachability::Reachable,
) -> Vec<(Span, Type, bool)> {
    (0..typed.exprs_len())
        .filter_map(|i| {
            let id = ExprId(u32::try_from(i).expect("expr ids fit in u32"));
            let TypedExprKind::PostfixUnary { target, .. } = &typed.try_expr(id).unwrap().kind
            else {
                return None;
            };
            let span = match target {
                PostfixTarget::Local { ident, .. } => ident.span,
                PostfixTarget::Global { name, .. } => name.span,
                PostfixTarget::Field { .. } | PostfixTarget::Index { .. } => return None,
            };
            let ty = typed
                .postfix_operand_types
                .get(&(span.file.0, span.start, span.end))?;
            Some((span, ty.clone(), reachable.expressions.contains(&id)))
        })
        .collect()
}

/// Each assignment to a variable written as a statement, with its value's
/// type. Without a `;` its span is the assignment's own, as in a `for` update.
fn assignment_statements(
    typed: &TypedAst,
    reachable: &typed_reachability::Reachable,
) -> Vec<(Span, Type)> {
    let mut out = Vec::new();
    for i in 0..typed.stmts_len() {
        let statement = typed
            .try_stmt(StmtId(u32::try_from(i).expect("stmt ids fit in u32")))
            .unwrap();
        if let TypedStmtKind::AssignLocal { value, .. } | TypedStmtKind::AssignGlobal { value, .. } =
            &statement.kind
            && !reachable.inner.contains(value)
        {
            out.push((statement.span, typed.written_type(*value).unwrap().clone()));
        }
    }
    out
}

/// `tsc`'s entries from a `.types` baseline, keyed by line in the case.
///
/// The baseline echoes the case without its `// @option:` lines, each source line
/// followed by `>text : type` entries for the expressions starting on it, so the
/// n-th non-blank line of the baseline is the n-th non-blank, non-option line of
/// the case.
fn read_baseline_types(path: &Path, source: &str) -> Result<BaselineEntriesByLine, String> {
    let baseline = fs::read_to_string(path).map_err(|e| {
        format!(
            "read {}: {e}; write it with typescript-baselines/write-baselines.cjs",
            rel(path)
        )
    })?;
    let case_lines = countable_line_numbers(source);
    let lines: Vec<&str> = baseline.lines().collect();
    let body_start = lines
        .iter()
        .position(|l| l.starts_with("=== "))
        .map_or(lines.len(), |i| i + 1);

    let mut entries = BaselineEntriesByLine::new();
    let mut source_index: Option<usize> = None;
    let mut after_entry = false;
    for (i, line) in lines.iter().enumerate().skip(body_start) {
        // Only the line under an entry is skipped as its caret line: an echoed
        // source line can look like one, inside a template literal or a comment.
        if std::mem::take(&mut after_entry) && is_caret_line(line) {
            continue;
        }
        // A `>` line is an entry only with its caret line under it; otherwise it is
        // an echoed source line that happens to start with `>`.
        let entry = line
            .strip_prefix('>')
            .zip(lines.get(i + 1).filter(|next| is_caret_line(next)))
            .and_then(|(entry, caret_line)| split_entry(entry, &caret_line[1..]));
        let Some(entry) = entry else {
            if !line.trim().is_empty() {
                source_index = Some(source_index.map_or(0, |n| n + 1));
            }
            continue;
        };
        after_entry = true;
        if let Some(&line_no) = source_index.and_then(|n| case_lines.get(n)) {
            entries.entry(line_no).or_default().push(entry);
        }
    }
    Ok(entries)
}

/// The line under an entry: `>`, a space per UTF-16 unit of the text and one
/// more, then `: ` and the carets under the type.
fn is_caret_line(line: &str) -> bool {
    line.strip_prefix('>')
        .filter(|rest| rest.starts_with(' '))
        .and_then(|rest| rest.trim_start_matches(' ').strip_prefix(": "))
        .is_some_and(|carets| carets.chars().all(|c| matches!(c, '^' | ' ')))
}

/// The 1-based numbers of the case's lines a baseline echoes: the non-blank lines
/// that are not `// @option:` lines. `tsc` drops a leading byte-order mark.
fn countable_line_numbers(source: &str) -> Vec<usize> {
    source
        .strip_prefix('\u{feff}')
        .unwrap_or(source)
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty() && !is_option_line(l))
        .map(|(i, _)| i + 1)
        .collect()
}

/// Splits a `>text : type` entry at the column of the ` : ` in the caret line
/// under it — the only reliable split, since the text can itself contain ` : `.
/// That column counts UTF-16 units of the text, as `tsc` measures strings.
fn split_entry(entry: &str, caret_line: &str) -> Option<BaselineEntry> {
    let text_units = caret_line.find(" : ")?;
    let mut units = 0;
    let colon = entry
        .char_indices()
        .find_map(|(byte, c)| {
            let at = (units == text_units).then_some(byte);
            units += c.len_utf16();
            at
        })
        .filter(|&byte| entry[byte..].starts_with(" : "))?;
    Some(BaselineEntry {
        text: collapse_whitespace(&entry[..colon]),
        ty: entry[colon + " : ".len()..].to_string(),
    })
}

struct BaselineError {
    line: usize,
    code: String,
    message: String,
}

/// Exact diagnostic codes emitted by TypeScript 7.1's scanner and parser
/// (`getSyntacticDiagnostics`). Semantic grammar checks that happen to carry
/// 1xxx/17xxx numbers (such as `TS1029`, `TS1117`, `TS17009`) are excluded.
const SYNTACTIC_DIAGNOSTIC_CODES: &[u32] = &[
    1002, 1003, 1005, 1007, 1010, 1011, 1012, 1034, 1068, 1069, 1084, 1109, 1110, 1121, 1124, 1125,
    1126, 1127, 1128, 1129, 1130, 1131, 1132, 1134, 1135, 1136, 1137, 1138, 1139, 1140, 1142, 1144,
    1145, 1146, 1160, 1161, 1177, 1178, 1179, 1180, 1181, 1185, 1198, 1199, 1206, 1209, 1223, 1228,
    1260, 1327, 1328, 1351, 1352, 1353, 1357, 1359, 1369, 1381, 1382, 1385, 1386, 1387, 1388, 1389,
    1390, 1433, 1434, 1435, 1436, 1437, 1438, 1439, 1440, 1441, 1442, 1443, 1453, 1472, 1477, 1478,
    1486, 1487, 1488, 1489, 1490, 1499, 1500, 1501, 1502, 1503, 1504, 1505, 1506, 1507, 1508, 1509,
    1510, 1511, 1512, 1513, 1514, 1515, 1516, 1517, 1518, 1519, 1520, 1521, 1522, 1523, 1524, 1525,
    1526, 1527, 1528, 1529, 1530, 1531, 1532, 1533, 1534, 1535, 1536, 1537, 1538, 2657, 2754, 2809,
    2819, 2880, 6188, 6189, 8002, 8003, 8004, 8005, 8006, 8008, 8009, 8010, 8011, 8012, 8013, 8016,
    8017, 8033, 8034, 8037, 8038, 8039, 17002, 17006, 17007, 17008, 17014, 17015, 17021, 18009,
    18016, 18026, 18029, 18030, 18062, 18063,
];

impl BaselineError {
    /// Whether this `tsc` diagnostic code is a syntactic (scanner/parser) error.
    fn is_syntactic(&self) -> bool {
        self.code
            .strip_prefix("TS")
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|num| SYNTACTIC_DIAGNOSTIC_CODES.binary_search(&num).is_ok())
    }
}

/// `tsc`'s errors in this case, one `file(line,col): error TSn: message` line each.
fn read_baseline_errors(case: &Path) -> Vec<BaselineError> {
    let Ok(text) = fs::read_to_string(case.with_extension("errors.txt")) else {
        return Vec::new();
    };
    let file_name = case
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut errors: Vec<BaselineError> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line
            .strip_prefix(file_name)
            .and_then(|r| r.strip_prefix('('))
        else {
            continue;
        };
        let Some((position, rest)) = rest.split_once("): error ") else {
            continue;
        };
        let Some((code, message)) = rest.split_once(": ") else {
            continue;
        };
        let Some(line_no) = position.split(',').next().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let entry = BaselineError {
            line: line_no,
            code: code.to_string(),
            message: message.to_string(),
        };
        if let Some(existing) = errors.iter_mut().find(|e| e.line == line_no) {
            if !existing.is_syntactic() && entry.is_syntactic() {
                *existing = entry;
            }
            continue;
        }
        errors.push(entry);
    }
    errors
}

/// The error of ours that stands for its line, plus all messages reported on
/// that line so an exact match with `tsc`'s own diagnostic always agrees.
struct LineError {
    message: String,
    messages: Vec<String>,
    unsupported: bool,
}

impl LineError {
    fn can_agree(&self) -> bool {
        !self.unsupported
    }

    fn agrees_with(&self, tsc_message: &str) -> bool {
        self.can_agree() || self.messages.iter().any(|m| m == tsc_message)
    }
}

/// One of our errors on each line: the first that lacks support, else the first.
fn errors_by_line(errors: Vec<case_errors::CaseError>) -> BTreeMap<usize, LineError> {
    let mut lines: BTreeMap<usize, LineError> = BTreeMap::new();
    for e in errors {
        let lacking = e.support == case_errors::Support::Lacking;
        match lines.get_mut(&e.line) {
            Some(kept) => {
                kept.messages.push(e.message.clone());
                if kept.can_agree() && lacking {
                    kept.message = e.message;
                    kept.unsupported = true;
                }
            }
            None => {
                lines.insert(
                    e.line,
                    LineError {
                        messages: vec![e.message.clone()],
                        message: e.message,
                        unsupported: lacking,
                    },
                );
            }
        }
    }
    lines
}

fn group_by_text(entries: &[BaselineEntry]) -> Vec<(&str, Vec<&str>)> {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for entry in entries {
        match groups.iter_mut().find(|(text, _)| *text == entry.text) {
            Some((_, types)) => types.push(&entry.ty),
            None => groups.push((&entry.text, vec![&entry.ty])),
        }
    }
    groups
}

fn span_text(source: &str, span: Span) -> Option<&str> {
    let (start, end) = (span.start as usize, span.end as usize);
    (start < end).then(|| source.get(start..end)).flatten()
}

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset.min(source.len())].matches('\n').count() + 1
}

/// A `// @name: value` compiler-option line, which the baseline writer leaves out.
fn is_option_line(line: &str) -> bool {
    case_files::option_line(line).is_some()
}

fn collect_files(dir: &Path, keep: &mut impl FnMut(&Path) -> bool, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir({}): {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_files(&path, keep, out);
        } else if keep(&path) {
            out.push(path);
        }
    }
}

fn rel(p: &Path) -> String {
    p.strip_prefix(ROOT).unwrap_or(p).display().to_string()
}

#[cfg(test)]
fn same_type(text: &str, tsc_ty: &str, our_ty: &str) -> bool {
    same_type_text(text, tsc_ty, our_ty)
}

#[cfg(test)]
fn normalize_type(ty: &str) -> ComparableType {
    type_compare::parse_type(ty)
}

#[test]
fn normalizing_keeps_a_function_union_member_distinct() {
    assert_ne!(
        normalize_type("(() => number) | string"),
        normalize_type("() => number | string")
    );
}

#[test]
fn normalizing_equates_equivalent_spellings() {
    assert_eq!(
        normalize_type("(T & object) | (T & null)"),
        normalize_type("(T & null) | (object & T)")
    );
    assert_ne!(
        normalize_type("T & ({} | null)"),
        normalize_type("(T & {}) | null")
    );
    assert_eq!(
        normalize_type("T & ({} | null)"),
        normalize_type("(T & {}) | (T & null)")
    );
    assert_eq!(
        normalize_type("string | (() => number)"),
        normalize_type("(() => number) | string")
    );
    assert_eq!(
        normalize_type("(value: number) => string | null"),
        normalize_type("(arg0: number) => null | string")
    );
    assert_eq!(
        normalize_type("{ p: string; m(): number; }"),
        normalize_type("{ m: () => number; p: string }")
    );
    assert_eq!(
        normalize_type(r#"{ "a b": number; readonly x: string; }"#),
        normalize_type(r#"{ readonly x: string; "a b": number }"#)
    );
    assert_eq!(
        normalize_type(r#""a\"b" | "c""#),
        normalize_type(r#""c" | "a\"b""#)
    );
    assert_eq!(
        normalize_type("[first: number, second: string]"),
        normalize_type("[number, string]")
    );
    assert_eq!(
        normalize_type("string | readonly (number | null)[]"),
        normalize_type("readonly (null | number)[] | string")
    );
}

#[test]
fn normalizing_index_signatures_ignores_only_parameter_names() {
    assert_eq!(
        normalize_type("{ readonly [name: string]: number | null; x: number; }"),
        normalize_type("{ x: number; readonly [key: string]: null | number }")
    );
    for distinct in [
        "{ [key: number]: number }",
        "{ readonly [key: string]: number }",
        "{ [key: string]: string }",
        "{ key: number }",
    ] {
        assert_ne!(
            normalize_type("{ [name: string]: number }"),
            normalize_type(distinct)
        );
    }
}

/// `(rule, tsc's text, ours)`, asserted equal when compared as types.
const TSC_ONLY_SPELLINGS: &[(&str, &str, &str)] = &[
    (
        "Record<string, V>",
        "Record<string, number | null>",
        "{ [key: string]: null | number }",
    ),
    ("ArrayIterator", "ArrayIterator<number>", "Iterator<number>"),
    (
        "optional undefined",
        "{ sn?: string | number | undefined; }",
        "{ sn?: number | string }",
    ),
    (
        "binding pattern",
        "([a, { b }, ...c]: number[]) => void",
        "(arg0: number[]) => void",
    ),
    (
        "literal beside its base",
        r#"string | "bar" | number | 1 | -2 | 1_000 | .5 | boolean | true | bigint | -1n"#,
        "bigint | boolean | number | string",
    ),
    (
        "single quotes",
        "(x?: 'hello') => void",
        r#"(arg0?: "hello") => void"#,
    ),
    ("quote in single quotes", r#"'a"b'"#, r#""a\"b""#),
    (
        "numeric property name",
        "{ 1: number; }",
        r#"{ "1": number }"#,
    ),
    (
        "keyword method name",
        r#"{ "new"(x: number): number; }"#,
        "{ new: (arg0: number) => number }",
    ),
    ("shadowed type parameter", "<T>() => T", "<T_1>() => T_1"),
    (
        "constrained generic signature",
        r#"<P extends Params>(params: P) => Omit<P, "a">"#,
        r#"<P_1 extends Params>(arg0: P_1) => Omit<P_1, "a">"#,
    ),
    (
        "mapped type",
        "{ [P in keyof T]: T[P]; }",
        "{ [P_1 in keyof T]: T[P_1] }",
    ),
    (
        "mapped type modifiers",
        "{ +readonly [P in K]+?: T; }",
        "{ readonly [P in K]?: T }",
    ),
    ("never in a union", "never | undefined", "undefined"),
    (
        "type predicate",
        "(x: unknown) => x is string",
        "(arg0: unknown) => boolean",
    ),
    ("this predicate", "() => this is A", "() => boolean"),
    (
        "assertion predicate",
        "(x: unknown) => asserts x is string",
        "(arg0: unknown) => void",
    ),
    (
        "plain assertion",
        "(x: unknown) => asserts x",
        "(arg0: unknown) => void",
    ),
    ("generic Record", "Record<K, T>", "{ [P_1 in K]: T }"),
    (
        "duplicate function union member",
        "(() => void) | (() => void)",
        "() => void",
    ),
    (
        "globalThis qualified name",
        "globalThis.Map<unknown, unknown>",
        "Map<unknown, unknown>",
    ),
    (
        "const type parameter",
        "<const U>(cb: () => U) => U[]",
        "<U_1>(arg0: () => U_1) => U_1[]",
    ),
    (
        "type parameter default",
        "<A = {}>() => A",
        "<A_1>() => A_1",
    ),
    (
        "rest of tuple",
        "(s: string, n?: number) => void",
        "(...arg0: [string, number?]) => void",
    ),
    (
        "optional never",
        "{ readonly value?: never; }",
        "{ readonly value?: undefined }",
    ),
    (
        "conditional with infer",
        "T extends Array<infer U> ? U : never",
        "T extends Array<infer U_1> ? U_1 : never",
    ),
    ("NoInfer", "(a: NoInfer<A>) => B", "(arg0: A) => B"),
    (
        "template literal without substitutions",
        "{ readonly a: `hello`; }",
        r#"{ readonly a: "hello" }"#,
    ),
    (
        "generic methods",
        "{ foo<T>(value: T): T; bar<M extends string>(): void; }",
        "{ bar: <M_2 extends string>() => void; foo: <T_1>(arg0: T_1) => T_1 }",
    ),
    (
        "objects intersected",
        "{ bar: number; } & { foo: number; }",
        "{ bar: number; foo: number }",
    ),
    (
        "union absorption of intersection",
        "T | (T & { s: string })",
        "T",
    ),
];

/// `(rule, tsc's text, ours)`, which must stay different when compared as types.
const DISTINCT_SPELLINGS: &[(&str, &str, &str)] = &[
    ("null and undefined", "null", "undefined"),
    (
        "nullable and optional values",
        "number | null",
        "number | undefined",
    ),
    ("undefined-only optional field", "{ a?: undefined }", "{}"),
    (
        "readonly undefined-only field",
        "{ readonly a?: undefined }",
        "{}",
    ),
    (
        "Record with a different key domain",
        "Record<number, string>",
        "{ [key: string]: string }",
    ),
    (
        "Record with three arguments",
        "Record<string, string, number>",
        "{ [key: string]: string }",
    ),
    (
        "optional null",
        "{ sn?: number | string }",
        "{ sn?: null | number | string }",
    ),
    (
        "required field",
        "{ sn: number | string }",
        "{ sn?: number | string }",
    ),
    (
        "our null for tsc's undefined field",
        "{ b?: undefined }",
        "{ b?: null }",
    ),
    ("undefined array", "{ a?: undefined[] }", "{}"),
    ("a bigint literal isn't a number", "number | 1n", "number"),
    (
        "a string literal isn't a number",
        r#"number | "1""#,
        "number",
    ),
    (
        "a string literal isn't a boolean",
        r#"boolean | "true""#,
        "boolean",
    ),
    ("a literal without its base", r#""bar" | number"#, "number"),
    (
        "a negative bigint literal isn't a number",
        "number | -1n",
        "number",
    ),
    (
        "a hex bigint literal isn't a number",
        "number | 0x1n",
        "number",
    ),
    (
        "a grouped union isn't a literal",
        r#"string | ("a" | number)"#,
        "string",
    ),
    ("a longer name isn't undefined", "{ a?: undefinedX }", "{}"),
    (
        "a predicate is not void",
        "(x: unknown) => x is string",
        "(arg0: unknown) => void",
    ),
    ("a type named is", "() => is", "() => boolean"),
    (
        "objects of one name intersected",
        "{ a: 1; } & { a: number; }",
        "{ a: 1 }",
    ),
    (
        "removed optionality",
        "{ [P in K]-?: T }",
        "{ [P in K]?: T }",
    ),
    ("indexed access index", "T[P]", "T[K]"),
];

#[test]
fn normalizing_reads_tsc_only_spellings_as_ours() {
    for (rule, tsc, ours) in TSC_ONLY_SPELLINGS {
        assert!(same_type("x", tsc, ours), "{rule}: {tsc} vs {ours}");
    }
}

#[test]
fn normalizing_keeps_distinct_types_distinct() {
    for (rule, tsc, ours) in DISTINCT_SPELLINGS {
        assert!(!same_type("x", tsc, ours), "{rule}: {tsc} vs {ours}");
    }
}

#[test]
fn contract_type_comparison_keeps_nominal_suffixes_and_strips_type_var_suffixes() {
    let class_foo_2 = Type::ClassRef {
        mangled: interpreter::mangle::package_symbol("main", "Foo_2"),
        package: interpreter::Package::user(),
        name: "Foo_2".to_string(),
        args: Vec::new(),
    };
    assert!(!same_contract_type("x", "Foo", &class_foo_2));
    assert!(same_contract_type("x", "Foo_2", &class_foo_2));

    let renamed_tv = Type::TypeVar("T_1".to_string());
    assert!(same_contract_type("x", "T", &renamed_tv));

    let numeric_key_obj = Type::Object {
        fields: BTreeMap::from([(
            "0".to_string(),
            interpreter::ObjectField::required(Type::Number),
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    assert!(same_contract_type("x", "{ 0: number; }", &numeric_key_obj));
}

#[test]
fn only_this_as_this_counts_as_its_class() {
    assert!(same_type("this", "this", "Base2<T>"));
    assert!(same_type("this", "this", "Derived"));
    assert!(same_type("this", "this", "Box<Map<K, V>>"));
    assert!(same_type("this", "this", "Box<() => void>"));
    assert!(!same_type("x", "this", "Base2<T>"));
    for not_a_class in [
        "<error>",
        "unknown",
        "any",
        "number",
        "A | B",
        "A<B> | C<D>",
        "A<B> & C<D>",
        "A<B>[]",
        "{ x: number }",
        "() => void",
    ] {
        assert!(!same_type("this", "this", not_a_class), "{not_a_class}");
    }
}

#[test]
fn normalizing_keeps_readonly_distinct() {
    assert_ne!(
        normalize_type("readonly number[]"),
        normalize_type("number[]")
    );
    assert_ne!(
        normalize_type("readonly number[][]"),
        normalize_type("(readonly number[])[]")
    );
}

#[test]
fn normalizing_drops_only_the_buffer_of_a_uint8array() {
    for buffer in ["ArrayBuffer", "ArrayBufferLike"] {
        assert_eq!(
            normalize_type(&format!("string | Uint8Array<{buffer}>")),
            normalize_type("Uint8Array | string")
        );
    }
    assert_ne!(
        normalize_type("Map<string, ArrayBuffer>"),
        normalize_type("Map")
    );
}

#[test]
fn only_a_single_literal_is_skipped() {
    for literal in [
        "+1",
        "1e-5",
        "-1E+5",
        "- 10000000000000",
        "1",
        "-1",
        "1.5",
        ".5",
        "0x10",
        "10n",
        "'a'",
        r#""a\"b""#,
        "`t`",
        "true",
        "null",
    ] {
        assert!(is_literal(literal), "{literal}");
    }
    for expression in [
        "_",
        "_1",
        "-_1",
        "_e1",
        "0xe-1",
        "1.5.toFixed",
        "1e3.toFixed",
        "1e",
        ".",
        r#""a" + "b""#,
        "'a' == 'b'",
        "`a${b}`",
        "NaN",
        "Infinity",
        "x",
        "- x",
        "-(1)",
        "- 1 + 2",
    ] {
        assert!(!is_literal(expression), "{expression}");
    }
}

#[test]
fn an_entry_splits_at_its_caret_column_in_utf16_units() {
    // The writer pads the caret line with one space per UTF-16 unit of the text.
    let caret = |text: &str, ty: &str| {
        format!(
            "{} : {}",
            " ".repeat(text.encode_utf16().count()),
            "^".repeat(ty.len())
        )
    };
    let text = r#"len("héllo")"#;
    let entry = split_entry(&format!("{text} : number"), &caret(text, "number")).expect("entry");
    assert_eq!((entry.text.as_str(), entry.ty.as_str()), (text, "number"));

    let ternary = split_entry("a ? b : c : string", &caret("a ? b : c", "string")).expect("entry");
    assert_eq!(ternary.text, "a ? b : c");
}

#[test]
fn caret_lines_are_told_from_echoed_source() {
    assert!(is_caret_line(">          : ^^^^^^"));
    assert!(!is_caret_line(">a ? b : c : string"));
    assert!(!is_caret_line("> 0;"), "a source line that starts with `>`");
}

#[test]
fn option_lines_match_the_baseline_writer() {
    for line in [
        "// @strict: true",
        "//@target: es5",
        "  // @x : y",
        "\u{feff}// @strict: true",
    ] {
        assert!(is_option_line(line), "{line:?}");
    }
    for line in [
        "// @ts-ignore: reason",
        "// @a.b: 1",
        "// strict: true",
        "// @: x",
    ] {
        assert!(!is_option_line(line), "{line:?}");
    }
}

#[test]
fn only_a_supported_or_matching_error_agrees_with_a_tsc_error_on_its_line() {
    let tsc = || {
        vec![BaselineError {
            line: 3,
            code: "TS2362".into(),
            message: "The left-hand side of an arithmetic operation must be ...".into(),
        }]
    };
    let ours = |unsupported: bool, message: &str| {
        BTreeMap::from([(
            3,
            LineError {
                message: message.into(),
                messages: vec![message.into()],
                unsupported,
            },
        )])
    };

    let lacking = ours(true, "any message");
    let (missed, extra) = compare_errors(tsc(), &lacking, &agreed_lines(&tsc(), &lacking));
    assert_eq!((missed.len(), extra.len()), (1, 1));
    assert!(extra[0].tsc_rejects);

    let supported = ours(false, "any message");
    let (missed, extra) = compare_errors(tsc(), &supported, &agreed_lines(&tsc(), &supported));
    assert_eq!((missed.len(), extra.len()), (0, 0));

    let exact_match = ours(
        true,
        "The left-hand side of an arithmetic operation must be ...",
    );
    let (missed, extra) = compare_errors(tsc(), &exact_match, &agreed_lines(&tsc(), &exact_match));
    assert_eq!((missed.len(), extra.len()), (0, 0));
}

#[test]
fn syntax_error_cases_do_not_expect_semantic_errors() {
    let make_tsc = || {
        vec![
            BaselineError {
                line: 8,
                code: "TS1109".into(),
                message: "Expression expected.".into(),
            },
            BaselineError {
                line: 4,
                code: "TS2863".into(),
                message: "A class cannot extend a primitive type like 'number'.".into(),
            },
        ]
    };
    // 1. Front end that stops at syntax errors (no semantic error on line 4).
    let syntax_only = BTreeMap::from([(
        8,
        LineError {
            message: "Expression expected.".into(),
            messages: vec!["Expression expected.".into()],
            unsupported: false,
        },
    )]);
    let (missed, extra) = compare_errors(
        make_tsc(),
        &syntax_only,
        &agreed_lines(&make_tsc(), &syntax_only),
    );
    assert!(
        missed.is_empty(),
        "semantic errors are not expected after a syntax error"
    );
    assert!(extra.is_empty());

    // 2. A missing syntactic error is still reported as `missed`.
    let empty_ours = BTreeMap::new();
    let (missed, extra) = compare_errors(
        make_tsc(),
        &empty_ours,
        &agreed_lines(&make_tsc(), &empty_ours),
    );
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].error.line, 8);
    assert!(extra.is_empty());

    // 3. A front end that also reports the semantic error on line 4 agrees on
    //    both lines and produces no `extra` error.
    let both_lines = BTreeMap::from([
        (
            8,
            LineError {
                message: "Expression expected.".into(),
                messages: vec!["Expression expected.".into()],
                unsupported: false,
            },
        ),
        (
            4,
            LineError {
                message: "cannot extend primitive".into(),
                messages: vec!["cannot extend primitive".into()],
                unsupported: false,
            },
        ),
    ]);
    let (missed, extra) = compare_errors(
        make_tsc(),
        &both_lines,
        &agreed_lines(&make_tsc(), &both_lines),
    );
    assert!(missed.is_empty());
    assert!(extra.is_empty());
}

#[test]
fn syntax_and_named_gaps_lack_support_and_other_errors_do_not() {
    let support_of_first = |source: &str| {
        let (_, errors) = case_errors::case_errors(source);
        errors.first().map(|e| e.support)
    };
    assert_eq!(
        support_of_first("let a: number = \"s\";\nfunction main(): void {}\n"),
        Some(case_errors::Support::Supported),
        "a type mismatch"
    );
    assert_eq!(
        support_of_first("let c: any = 1;\nfunction main(): void {}\n"),
        Some(case_errors::Support::Lacking),
        "`any`"
    );
    assert_eq!(
        support_of_first("function main(): void { const a = 1; a = 2; }\n"),
        Some(case_errors::Support::Supported),
        "a check `tsc` makes too"
    );
    assert_eq!(
        support_of_first("type D<T, T> = T;\nfunction main(): void {}\n"),
        Some(case_errors::Support::Unclear),
        "a repeated name, which `tsc` takes where it merges declarations"
    );
    // Support is judged by the diagnostic itself. A token our parser doesn't take
    // is a mistake or syntax we lack, by what `tsc` says of the line.
    for syntax in [
        "Expression expected.",
        "',' expected.",
        "Unterminated string literal.",
    ] {
        assert_eq!(
            case_errors::support_of_message(syntax),
            case_errors::Support::Unclear,
            "{syntax}"
        );
    }
    for ts_diag in [
        "Numeric separators are not allowed here.",
        "Octal literals are not allowed. Use the syntax '0o0'.",
        "Decimals with leading zeros are not allowed.",
        "'super' may not use type arguments.",
        "An unary expression with the '-' operator is not allowed in the left-hand side of an exponentiation expression.",
        "The 'with' statement is not supported. All symbols in a 'with' block will have type 'any'.",
    ] {
        assert_eq!(
            case_errors::support_of_message(ts_diag),
            case_errors::Support::Supported,
            "{ts_diag}"
        );
    }
    for lacking in [
        "Cannot find name 'PromiseLike'.",
        "`any` is not supported",
        "this compiler cannot lower a `return` of a value to the runtime's typed AST yet",
    ] {
        assert_eq!(
            case_errors::support_of_message(lacking),
            case_errors::Support::Lacking,
            "{lacking}"
        );
    }
}

#[test]
fn entries_prefer_retained_loop_reads_and_keep_erased_source_nodes() {
    let loop_case =
        Path::new(ROOT).join("typescript/controlFlow/controlFlowNoIntermediateErrors.ts");
    let loop_report = compare_case(&loop_case).expect("loop conformance case");
    assert!(
        loop_report
            .compared
            .iter()
            .any(|e| e.line == 12 && e.text == "code"),
        "retained loop read should be compared"
    );
    assert!(
        loop_report.type_divergences.is_empty(),
        "{}",
        loop_report.render()
    );

    let overload_case =
        Path::new(ROOT).join("typescript/types/stringLiteral/stringLiteralTypesOverloads04.ts");
    let overload_report = compare_case(&overload_case).expect("overload conformance case");
    for (line, text) in [(8, "z"), (8, "y"), (9, "z")] {
        assert!(
            overload_report
                .compared
                .iter()
                .any(|e| e.line == line && e.text == text),
            "expected compared entry `{text}` on line {line}"
        );
    }
    assert!(
        overload_report.type_divergences.is_empty(),
        "{}",
        overload_report.render()
    );
}

#[test]
fn entries_skip_narrowed_same_span_source_and_pair_held_optional_chains() {
    use interpreter::{BinOp, FileId, Ident, TypedExpr, TypedStmt};
    use submilli_front_end::narrowing::{BindingId, CastInfo, CastKind, ReferencePath, ScopeId};

    // 1. A per-read `Narrowed` shares its span with its slot-load `source`
    //    (declared `string | number`) and its narrowed inner ref; `entries_by_line`
    //    must report the narrowed type (`string`), not the declared slot type.
    let source = "x;\n";
    let span_x = Span {
        file: FileId(0),
        start: 0,
        end: 1,
    };
    let mut tree = TypedAst::new();
    let slot_load = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "x".to_string(),
                    span: span_x,
                },
                boxed: false,
            },
            span: span_x,
            ty: Type::union(vec![Type::String, Type::Number]),
        })
        .unwrap();
    let inner_ref = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "#narrow_0".to_string(),
                    span: span_x,
                },
                boxed: false,
            },
            span: span_x,
            ty: Type::String,
        })
        .unwrap();
    let narrowed = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Narrowed {
                path: ReferencePath {
                    root: BindingId::Local {
                        name: "x".to_string(),
                        decl_scope: ScopeId(0),
                    },
                    chain: Vec::new(),
                },
                source: slot_load,
                binding: Ident {
                    name: "#narrow_0".to_string(),
                    span: span_x,
                },
                cast_info: CastInfo {
                    from_ty: Type::union(vec![Type::String, Type::Number]),
                    to_ty: Type::String,
                    cast_kind: CastKind::NonNull,
                },
                inner: inner_ref,
            },
            span: span_x,
            ty: Type::String,
        })
        .unwrap();
    let stmt = tree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Expr(narrowed),
            span: span_x,
        })
        .unwrap();
    tree.top_level_statements.push(stmt);

    let entries = entries_by_line(&tree, source);
    let x_entry = entries
        .get(&1)
        .unwrap()
        .iter()
        .find(|e| e.text == "x")
        .unwrap();
    assert_eq!(x_entry.ty, Type::String);

    // 2. A held optional chain `o?.a.b`:
    //    `Sequence { const #chain_0 = o; #chain_0 === undefined ? undefined : narrowed(#chain_0).a.b }`
    //    `o` keeps its own type (not shadowed by the same-span Ternary),
    //    intermediate `o?.a` is widened with `| undefined`, and `o?.a.b` keeps `number | undefined`.
    let chain_src = "o?.a.b\n";
    let sp = |start: u32, end: u32| Span {
        file: FileId(0),
        start,
        end,
    };
    let a_obj_ty = Type::Object {
        fields: BTreeMap::from([(
            "b".to_string(),
            interpreter::ObjectField::required(Type::Number),
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let o_obj_ty = Type::Object {
        fields: BTreeMap::from([(
            "a".to_string(),
            interpreter::ObjectField::required(a_obj_ty.clone()),
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let o_ty = Type::union(vec![o_obj_ty.clone(), Type::Undefined]);
    let mut ctree = TypedAst::new();
    let o_read = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "o".to_string(),
                    span: sp(0, 1),
                },
                boxed: false,
            },
            span: sp(0, 1),
            ty: o_ty.clone(),
        })
        .unwrap();
    let chain_decl = ctree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Const {
                name: Ident {
                    name: "#chain_0".to_string(),
                    span: sp(0, 1),
                },
                ty: o_ty.clone(),
                value: o_read,
                doc: None,
            },
            span: sp(0, 1),
        })
        .unwrap();
    let tmp_ref_cond = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "#chain_0".to_string(),
                    span: sp(0, 1),
                },
                boxed: false,
            },
            span: sp(0, 1),
            ty: o_ty.clone(),
        })
        .unwrap();
    let undef_lit = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Undefined,
            span: sp(0, 1),
            ty: Type::Undefined,
        })
        .unwrap();
    let cond = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinOp::Eq,
                lhs: tmp_ref_cond,
                rhs: undef_lit,
            },
            span: sp(0, 1),
            ty: Type::Boolean,
        })
        .unwrap();
    let then_undef = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Undefined,
            span: sp(0, 1),
            ty: Type::Undefined,
        })
        .unwrap();
    let tmp_ref_else = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "#chain_0".to_string(),
                    span: sp(0, 1),
                },
                boxed: false,
            },
            span: sp(0, 1),
            ty: o_ty.clone(),
        })
        .unwrap();
    let narrow_chain = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Narrowed {
                path: ReferencePath {
                    root: BindingId::Local {
                        name: "#chain_0".to_string(),
                        decl_scope: ScopeId(0),
                    },
                    chain: Vec::new(),
                },
                source: tmp_ref_else,
                binding: Ident {
                    name: "#narrow_1".to_string(),
                    span: sp(0, 1),
                },
                cast_info: CastInfo {
                    from_ty: o_ty.clone(),
                    to_ty: o_obj_ty.clone(),
                    cast_kind: CastKind::NonNull,
                },
                inner: tmp_ref_else,
            },
            span: sp(0, 1),
            ty: o_obj_ty.clone(),
        })
        .unwrap();
    let step_a = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: narrow_chain,
                name: Ident {
                    name: "a".to_string(),
                    span: sp(3, 4),
                },
                private_name: None,
            },
            span: sp(0, 4),
            ty: a_obj_ty.clone(),
        })
        .unwrap();
    let step_b = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: step_a,
                name: Ident {
                    name: "b".to_string(),
                    span: sp(5, 6),
                },
                private_name: None,
            },
            span: sp(0, 6),
            ty: Type::Number,
        })
        .unwrap();
    let chain_res_ty = Type::union(vec![Type::Number, Type::Undefined]);
    let ternary = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Ternary {
                cond,
                then_: then_undef,
                else_: step_b,
            },
            span: sp(0, 1),
            ty: chain_res_ty.clone(),
        })
        .unwrap();
    let seq = ctree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Sequence {
                stmts: vec![chain_decl],
                result: ternary,
            },
            span: sp(0, 6),
            ty: chain_res_ty.clone(),
        })
        .unwrap();
    let root_stmt = ctree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Expr(seq),
            span: sp(0, 6),
        })
        .unwrap();
    ctree.top_level_statements.push(root_stmt);

    let chain_entries = entries_by_line(&ctree, chain_src);
    let line1 = chain_entries.get(&1).unwrap();
    let find = |text: &str| &line1.iter().find(|e| e.text == text).unwrap().ty;
    assert_eq!(
        *find("o"),
        o_ty,
        "tested receiver must not be shadowed by Ternary"
    );
    assert_eq!(
        *find("o?.a"),
        Type::union(vec![a_obj_ty.clone(), Type::Undefined]),
        "intermediate held-chain step must carry | undefined"
    );
    assert_eq!(*find("o?.a.b"), chain_res_ty);

    // 3. Held optional chain on a NON-identifier receiver (`o.a?.b!.c`):
    //    `o.a` has `Claim::Expression`, so `Ternary`, `Ternary.cond`, and the
    //    same-span `Narrowed` receiver view on `#chain_1` must all be marked
    //    `inner` rather than shadowing `o.a`; intermediate `NonNullAssert`
    //    (`o.a?.b!`) still widens with `| undefined`.
    let member_chain_src = "o.a?.b!.c;\n";
    let span_o = Span {
        file: FileId(0),
        start: 0,
        end: 1,
    };
    let span_oa = Span {
        file: FileId(0),
        start: 0,
        end: 3,
    };
    let span_oab = Span {
        file: FileId(0),
        start: 0,
        end: 6,
    };
    let span_oab_nn = Span {
        file: FileId(0),
        start: 0,
        end: 7,
    };
    let span_oab_c = Span {
        file: FileId(0),
        start: 0,
        end: 9,
    };
    let b_obj_ty = Type::Object {
        fields: BTreeMap::from([(
            "c".to_string(),
            interpreter::ObjectField::required(Type::String),
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let oa_non_null_ty = Type::Object {
        fields: BTreeMap::from([(
            "b".to_string(),
            interpreter::ObjectField::required(Type::union(vec![
                b_obj_ty.clone(),
                Type::Undefined,
            ])),
        )]),
        index: None,
        more_indexes: Vec::new(),
    };
    let oa_ty = Type::union(vec![oa_non_null_ty.clone(), Type::Undefined]);
    let mut mtree = TypedAst::new();
    let o_ref = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "o".to_string(),
                    span: span_o,
                },
                boxed: false,
            },
            span: span_o,
            ty: Type::Unknown,
        })
        .unwrap();
    let oa_read = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: o_ref,
                name: Ident {
                    name: "a".to_string(),
                    span: span_oa,
                },
                private_name: None,
            },
            span: span_oa,
            ty: oa_ty.clone(),
        })
        .unwrap();
    let bind_chain1 = mtree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Const {
                name: Ident {
                    name: "#chain_1".to_string(),
                    span: span_oa,
                },
                ty: oa_ty.clone(),
                value: oa_read,
                doc: None,
            },
            span: span_oa,
        })
        .unwrap();
    let temp1_cond = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "#chain_1".to_string(),
                    span: span_oa,
                },
                boxed: false,
            },
            span: span_oa,
            ty: oa_ty.clone(),
        })
        .unwrap();
    let undef_lit = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Undefined,
            span: span_oa,
            ty: Type::Undefined,
        })
        .unwrap();
    let cond_eq = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinOp::Eq,
                lhs: temp1_cond,
                rhs: undef_lit,
            },
            span: span_oa,
            ty: Type::Boolean,
        })
        .unwrap();
    let absent1 = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Undefined,
            span: span_oab_c,
            ty: Type::Undefined,
        })
        .unwrap();
    let temp1_else = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "#chain_1".to_string(),
                    span: span_oa,
                },
                boxed: false,
            },
            span: span_oa,
            ty: oa_ty.clone(),
        })
        .unwrap();
    let temp1_narrowed = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Narrowed {
                path: ReferencePath {
                    root: BindingId::Local {
                        name: "#chain_1".to_string(),
                        decl_scope: ScopeId(0),
                    },
                    chain: Vec::new(),
                },
                source: temp1_else,
                binding: Ident {
                    name: "#narrow_1".to_string(),
                    span: span_oa,
                },
                cast_info: CastInfo {
                    from_ty: oa_ty.clone(),
                    to_ty: oa_non_null_ty.clone(),
                    cast_kind: CastKind::NonNull,
                },
                inner: temp1_else,
            },
            span: span_oa,
            ty: oa_non_null_ty.clone(),
        })
        .unwrap();
    let step_b = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: temp1_narrowed,
                name: Ident {
                    name: "b".to_string(),
                    span: span_oab,
                },
                private_name: None,
            },
            span: span_oab,
            ty: Type::union(vec![b_obj_ty.clone(), Type::Undefined]),
        })
        .unwrap();
    let step_b_nn = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::NonNullAssert { value: step_b },
            span: span_oab_nn,
            ty: b_obj_ty.clone(),
        })
        .unwrap();
    let step_c = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: step_b_nn,
                name: Ident {
                    name: "c".to_string(),
                    span: span_oab_c,
                },
                private_name: None,
            },
            span: span_oab_c,
            ty: Type::String,
        })
        .unwrap();
    let ternary1 = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Ternary {
                cond: cond_eq,
                then_: absent1,
                else_: step_c,
            },
            span: span_oa,
            ty: Type::union(vec![Type::String, Type::Undefined]),
        })
        .unwrap();
    let seq1 = mtree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Sequence {
                stmts: vec![bind_chain1],
                result: ternary1,
            },
            span: span_oab_c,
            ty: Type::union(vec![Type::String, Type::Undefined]),
        })
        .unwrap();
    let stmt1 = mtree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Expr(seq1),
            span: span_oab_c,
        })
        .unwrap();
    mtree.top_level_statements.push(stmt1);

    let m_entries = entries_by_line(&mtree, member_chain_src);
    let m_line1 = m_entries.get(&1).unwrap();
    let m_find = |text: &str| &m_line1.iter().find(|e| e.text == text).unwrap().ty;
    assert_eq!(
        *m_find("o.a"),
        oa_ty,
        "non-identifier receiver `o.a` must not be shadowed by cond or narrowed #chain view"
    );
    assert_eq!(
        *m_find("o.a?.b!"),
        Type::union(vec![b_obj_ty, Type::Undefined]),
        "intermediate NonNullAssert inside held optional chain keeps | undefined"
    );
    assert_eq!(
        *m_find("o.a?.b!.c"),
        Type::union(vec![Type::String, Type::Undefined])
    );
}

#[test]
fn optional_parameters_normalize_redundant_undefined_without_losing_requiredness() {
    assert!(same_type(
        "x",
        "{ a?: number }",
        "{ a?: number | undefined }"
    ));
    assert_eq!(
        normalize_type("(x?: number | undefined) => void"),
        normalize_type("(arg0?: number) => void")
    );
    assert_ne!(
        normalize_type("(x: number | undefined) => void"),
        normalize_type("(arg0?: number) => void")
    );
    assert_eq!(
        normalize_type("[x?: number, y?: string]"),
        normalize_type("[number?, string?]")
    );
    assert_eq!(
        normalize_type("[x: number, y?: string]"),
        normalize_type("[number, (string | undefined)?]")
    );
    assert_ne!(
        normalize_type("[number, string | undefined]"),
        normalize_type("[number, string?]")
    );
    assert_eq!(
        normalize_type("{ m?(x: number): string }"),
        normalize_type("{ m?: (arg0: number) => string }")
    );
}

#[test]
fn entries_report_defaulted_parameter_reads_without_raw_storage_undefined() {
    let source = "function read(value: number | null = 7): number | null {\n  const result = value;\n  return result;\n}\nfunction main(): void {}\n";
    let (typed, errors) = case_errors::case_errors(source);
    assert!(
        errors.is_empty(),
        "unexpected errors: {:?}",
        errors
            .iter()
            .map(|error| &error.message)
            .collect::<Vec<_>>()
    );
    let entries = entries_by_line(&typed, source);
    let declaration = entries
        .get(&1)
        .unwrap()
        .iter()
        .find(|entry| entry.text == "value")
        .unwrap();
    assert!(same_contract_type(
        "value",
        "number | null",
        &declaration.ty,
    ));
    let value = entries
        .get(&2)
        .unwrap()
        .iter()
        .find(|entry| entry.text == "value")
        .unwrap();
    assert!(same_contract_type("value", "number | null", &value.ty));
}

#[test]
fn entries_preserve_explicit_undefined_in_defaulted_parameter_declarations() {
    let source = "function read(value: number | undefined = 7): number {\n  return value;\n}\nfunction main(): void {}\n";
    let (typed, errors) = case_errors::case_errors(source);
    assert!(
        errors.is_empty(),
        "unexpected errors: {:?}",
        errors
            .iter()
            .map(|error| &error.message)
            .collect::<Vec<_>>()
    );
    let entries = entries_by_line(&typed, source);
    for (line, expected) in [(1, "number | undefined"), (2, "number")] {
        let value = entries
            .get(&line)
            .unwrap()
            .iter()
            .find(|entry| entry.text == "value")
            .unwrap();
        assert!(same_contract_type("value", expected, &value.ty));
    }
}

#[test]
fn entries_keep_undefined_in_optional_parameter_reads() {
    let source = "function read(value?: number): number | undefined {\n  return value;\n}\nfunction main(): void {}\n";
    let (typed, errors) = case_errors::case_errors(source);
    assert!(
        errors.is_empty(),
        "unexpected errors: {:?}",
        errors
            .iter()
            .map(|error| &error.message)
            .collect::<Vec<_>>()
    );
    let entries = entries_by_line(&typed, source);
    let value = entries
        .get(&2)
        .unwrap()
        .iter()
        .find(|entry| entry.text == "value")
        .unwrap();
    assert!(same_contract_type("value", "number | undefined", &value.ty));
}

#[test]
fn entries_keep_numeric_keys_and_authored_string_conversions_distinct() {
    let source = "enum Key { A, B }\nconst record: Record<number, boolean> = {};\nconst a = record[0 as 0 | 1];\nconst b = record[Key.A];\nconst n = 1;\nconst text = String(n);\nconst method = n.toString();\nfunction main(): void {}\n";
    let (typed, errors) = case_errors::case_errors(source);
    assert!(
        errors.is_empty(),
        "{:?}",
        errors
            .iter()
            .map(|error| &error.message)
            .collect::<Vec<_>>()
    );
    let entries = entries_by_line(&typed, source);
    let find = |text: &str| {
        entries
            .values()
            .flatten()
            .find(|entry| entry.text == text)
            .unwrap()
    };
    assert!(same_contract_type(
        "0 as 0 | 1",
        "0 | 1",
        &find("0 as 0 | 1").ty,
    ));
    assert_ne!(find("Key.A").ty, Type::String);
    assert_eq!(find("String(n)").ty, Type::String);
    assert_eq!(find("n.toString()").ty, Type::String);
    assert!(same_type(
        "numeric record",
        "Record<number, boolean>",
        "{ [key: number]: boolean }"
    ));
}

#[test]
fn parameter_initialization_copies_do_not_create_source_reads() {
    let source = "const read = (value?: number): number | undefined => value;\n\
                  function destructured({ item }: { item: number }): number { return item; }\n\
                  function main(): void {}\n";
    let (typed, errors) = case_errors::case_errors(source);
    assert!(
        errors.is_empty(),
        "unexpected errors: {:?}",
        errors
            .iter()
            .map(|error| &error.message)
            .collect::<Vec<_>>()
    );
    assert!(!typed.parameter_inputs.is_empty());
    let entries = entries_by_line(&typed, source);
    let reads: Vec<_> = entries
        .values()
        .flatten()
        .filter(|entry| entry.text == "value")
        .collect();
    assert_eq!(reads.len(), 1, "only the closure body's authored read");
    assert!(same_contract_type(
        "value",
        "number | undefined",
        &reads[0].ty,
    ));
    let items: Vec<_> = entries
        .values()
        .flatten()
        .filter(|entry| entry.text == "item")
        .collect();
    assert_eq!(items.len(), 2, "the destructured binding and body read");
    assert!(items.iter().all(|entry| entry.ty == Type::Number));
}

#[test]
fn non_nullable_of_a_type_parameter_is_its_intersection_with_empty_object() {
    assert!(same_type("x", "NonNullable<T>", "T & {}"));
    assert!(same_type("x", "NonNullable<T>", "NonNullable<T>"));
    assert!(same_type("x", "NonNullable<T>[K]", "NonNullable<T>[K]"));
    assert!(same_type("x", "U | NonNullable<T>", "U | (T & {})"));
    assert!(same_type(
        "x",
        "NonNullable<A | B> | NonNullable<T>",
        "NonNullable<A | B> | (T & {})"
    ));
    assert!(!same_type("x", "NonNullable<T>", "T"));
}

#[test]
fn contract_type_comparison_handles_templates_quoted_spaces_and_lifted_locals() {
    let template_union = Type::union(vec![
        Type::TemplateLiteral {
            parts: vec![String::new(), " is wrong!".to_string()],
            substitutions: vec![Type::String],
        },
        Type::Undefined,
    ]);
    assert!(same_contract_type(
        "err",
        "`${string} is wrong!` | undefined",
        &template_union,
    ));

    let spaced_fields = Type::Object {
        fields: [
            (
                "   ".to_string(),
                submilli_front_end::ObjectField::required(Type::Number),
            ),
            (
                "a   b".to_string(),
                submilli_front_end::ObjectField::required(Type::String),
            ),
        ]
        .into(),
        index: None,
        more_indexes: Vec::new(),
    };
    assert!(same_contract_type(
        "obj",
        r#"{ "   ": number; "a   b": string; }"#,
        &spaced_fields,
    ));

    let lifted_local = Type::InterfaceRef {
        mangled: interpreter::mangle::package_symbol("main", "T%1"),
        package: interpreter::Package::user(),
        name: "T%1".to_string(),
        args: Vec::new(),
    };
    assert!(same_contract_type("v", "T", &lifted_local));

    // ReadonlyMap / ReadonlySet / ReadonlyArray and lifted local enum names.
    let ro_map = Type::Readonly(Box::new(Type::ClassRef {
        mangled: interpreter::mangle::package_symbol("prelude", "Map"),
        package: interpreter::Package::prelude(),
        name: "Map".to_string(),
        args: vec![Type::String, Type::Number],
    }));
    assert!(same_contract_type(
        "m",
        "ReadonlyMap<string, number>",
        &ro_map
    ));
    let ro_arr = Type::Readonly(Box::new(Type::Array(Box::new(Type::String))));
    assert!(same_contract_type("a", "ReadonlyArray<string>", &ro_arr));

    let lifted_enum = Type::NumberEnum {
        mangled: interpreter::mangle::package_symbol("main", "E%1"),
        package: interpreter::Package::user(),
        name: "E%1".to_string(),
        member: None,
    };
    assert!(same_contract_type("e", "E", &lifted_enum));

    // Generic function constraint containing `=>`, template-literal `infer`,
    // nested conditional `infer`, positive scientific notation, and `<error>`.
    assert!(same_type(
        "f",
        "<T extends () => void>(f: T) => T",
        "<U extends () => void>(arg0: U) => U",
    ));
    assert!(same_type(
        "x",
        "T extends `prefix_${infer U}` ? U : never",
        "T extends `prefix_${infer V}` ? V : never",
    ));
    assert!(same_type(
        "x",
        "T extends (X extends infer B ? B : never) ? A : never",
        "T extends (X extends infer C ? C : never) ? A : never",
    ));
    assert!(same_type(
        "x",
        "T extends [X extends infer B ? B : never, infer U] ? U : never",
        "T extends [X extends infer C ? C : never, infer V] ? V : never",
    ));
    assert!(same_type(
        "x",
        "T extends { a: X extends number ? 1 : 2; b: infer V } ? V : never",
        "T extends { a: X extends number ? 1 : 2; b: infer W } ? W : never",
    ));
    assert!(same_type(
        "x",
        "T extends [infer U extends string, infer V, X extends number ? 1 : 2] ? [U, V] : never",
        "T extends [infer A extends string, infer B, X extends number ? 1 : 2] ? [A, B] : never",
    ));
    assert!(same_type(
        "x",
        "T extends (<K extends Box<infer U> = X extends infer B ? B : never>(x: K) => infer R) ? [U, R] : never",
        "T extends (<M extends Box<infer V> = X extends infer C ? C : never>(y: M) => infer S) ? [V, S] : never",
    ));
    assert!(same_contract_type(
        "n",
        "1e+21",
        &Type::NumberLiteral(submilli_front_end::types::LiteralF64(1e21)),
    ));
    assert!(same_type("n", "number | 1e+21", "number"));
    assert!(same_contract_type("e", "<error>", &Type::Error));

    // Error-recovery matching across direct, nested, and inline-alias `Type::Error`
    // without treating non-error aliases as error recovery.
    assert!(contains_error_type(&Type::Error));
    assert!(contains_error_type(&Type::Array(Box::new(Type::Error))));
    let err_alias = Type::Alias {
        mangled: interpreter::mangle::package_symbol("main", "Bad"),
        package: interpreter::Package::user(),
        name: "Bad".to_string(),
        args: Vec::new(),
        ty: Box::new(Type::Error),
    };
    let ok_alias = Type::Alias {
        mangled: interpreter::mangle::package_symbol("main", "Num"),
        package: interpreter::Package::user(),
        name: "Num".to_string(),
        args: Vec::new(),
        ty: Box::new(Type::Number),
    };
    assert!(contains_error_type(&err_alias));
    assert!(!contains_error_type(&ok_alias));
    assert!(is_error_recovery_match("any", &Type::Error, false));
    assert!(is_error_recovery_match(
        "any[]",
        &Type::Array(Box::new(Type::Error)),
        false,
    ));
    assert!(is_error_recovery_match("any", &err_alias, false));
    assert!(is_error_recovery_match(
        "any[]",
        &Type::Array(Box::new(err_alias)),
        false,
    ));
    assert!(is_error_recovery_match(
        "any",
        &Type::Union(vec![Type::Error, Type::Number]),
        false,
    ));
    assert!(is_error_recovery_match(
        "any",
        &Type::Intersection(vec![Type::Error, Type::Number]),
        false,
    ));
    assert!(is_error_recovery_match(
        "never",
        &Type::Intersection(vec![Type::Error, Type::Never]),
        false,
    ));
    assert!(is_error_recovery_match(
        "any",
        &Type::Refined {
            original: Box::new(Type::Number),
            ty: Box::new(Type::Error),
        },
        false,
    ));
    assert!(is_error_recovery_match(
        "any[]",
        &Type::Union(vec![Type::Array(Box::new(Type::Error)), Type::Undefined]),
        true,
    ));
    assert!(!is_error_recovery_match(
        "any[]",
        &Type::Union(vec![Type::Array(Box::new(Type::Error)), Type::Undefined]),
        false,
    ));
    assert!(!is_error_recovery_match("number", &ok_alias, false));
    assert!(!is_error_recovery_match("number", &Type::Number, false));
}

#[test]
fn read_baseline_errors_prefers_syntactic_over_earlier_semantic_on_same_line() {
    let dir = std::env::temp_dir().join(format!(
        "submilli-baseline-errors-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let case_path = dir.join("case.ts");
    std::fs::write(
        case_path.with_extension("errors.txt"),
        "case.ts(5,1): error TS2304: Cannot find name 'x'.\ncase.ts(5,6): error TS1005: ';' expected.\n",
    )
    .unwrap();
    let errors = read_baseline_errors(&case_path);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].line, 5);
    assert_eq!(errors[0].code, "TS1005");
    assert!(errors[0].is_syntactic());
}

#[test]
fn held_optional_chain_handles_local_narrow_ref_instantiate_and_void_else_undefined() {
    use interpreter::{Ident, TypedExpr, TypedExprKind, TypedStmt, TypedStmtKind};
    use submilli_front_end::narrowing::{BindingId, ReferencePath, ScopeId};

    let source = "o?.fn<number>(1);\n";
    let span = |start: u32, end: u32| Span::new(interpreter::FileId(0), start, end).unwrap();
    let span_o = span(0, 1);
    let span_fn = span(0, 5);
    let span_inst = span(0, 13);
    let span_arg = span(14, 15);
    let span_all = span(0, 16);
    let fn_ty = Type::Function {
        generics: Default::default(),
        params: vec![Type::Number],
        optional: 0,
        ret: Box::new(Type::Void),
        has_rest: false,
        predicate: None,
    };
    let obj_ty = Type::Object {
        fields: [(
            "fn".to_string(),
            submilli_front_end::ObjectField::required(fn_ty.clone()),
        )]
        .into(),
        index: None,
        more_indexes: Vec::new(),
    };
    let opt_obj_ty = Type::union(vec![obj_ty.clone(), Type::Undefined]);

    let mut tree = TypedAst::new();
    let read_o = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "o".to_string(),
                    span: span_o,
                },
                boxed: false,
            },
            span: span_o,
            ty: opt_obj_ty.clone(),
        })
        .unwrap();
    let bind_chain = tree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Const {
                name: Ident {
                    name: "#chain_0".to_string(),
                    span: span_o,
                },
                ty: opt_obj_ty.clone(),
                value: read_o,
                doc: None,
            },
            span: span_o,
        })
        .unwrap();
    let cond = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Boolean(true),
            span: span_o,
            ty: Type::Boolean,
        })
        .unwrap();
    // Narrowed shadow using the `#narrow_N` binding contract with `path.root = Local("#chain_0")`.
    let narrowed_temp = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalNarrowRef {
                binding: Ident {
                    name: "#narrow_1".to_string(),
                    span: span_o,
                },
                path: ReferencePath {
                    root: BindingId::Local {
                        name: "#chain_0".to_string(),
                        decl_scope: ScopeId(0),
                    },
                    chain: Vec::new(),
                },
            },
            span: span_o,
            ty: obj_ty,
        })
        .unwrap();
    let field_fn = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: narrowed_temp,
                name: Ident {
                    name: "fn".to_string(),
                    span: span_fn,
                },
                private_name: None,
            },
            span: span_fn,
            ty: fn_ty.clone(),
        })
        .unwrap();
    let inst_fn = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::InstantiateFunction {
                value: field_fn,
                type_args: vec![Type::Number],
            },
            span: span_inst,
            ty: fn_ty,
        })
        .unwrap();
    let arg_one = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Number(1.0),
            span: span_arg,
            ty: Type::Number,
        })
        .unwrap();
    let call = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::CallClosure {
                callee: inst_fn,
                receiver: None,
                type_args: Vec::new(),
                args: vec![arg_one],
            },
            span: span_all,
            ty: Type::Void,
        })
        .unwrap();
    let absent_else = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Undefined,
            span: span_all,
            ty: Type::Undefined,
        })
        .unwrap();
    // Note `else_: Undefined` polarity (non-nullish check in `cond`).
    let ternary = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Ternary {
                cond,
                then_: call,
                else_: absent_else,
            },
            span: span_all,
            ty: Type::Void,
        })
        .unwrap();
    let seq = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Sequence {
                stmts: vec![bind_chain],
                result: ternary,
            },
            span: span_all,
            ty: Type::Void,
        })
        .unwrap();
    let stmt = tree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Expr(seq),
            span: span_all,
        })
        .unwrap();
    tree.top_level_statements.push(stmt);

    let entries = entries_by_line(&tree, source);
    let line1 = entries.get(&1).unwrap();
    let find = |text: &str| &line1.iter().find(|e| e.text == text).unwrap().ty;
    assert_eq!(
        *find("o"),
        opt_obj_ty,
        "LocalNarrowRef to #chain_0 must not shadow authored `o`"
    );
    assert!(
        same_contract_type(
            "o?.fn<number>",
            "((arg0: number) => void) | undefined",
            find("o?.fn<number>")
        ),
        "InstantiateFunction inside held optional chain must widen with | undefined"
    );
    assert_eq!(
        *find("o?.fn<number>(1)"),
        Type::union(vec![Type::Void, Type::Undefined]),
        "void optional chain with else_: Undefined must widen with | undefined"
    );
}

#[test]
fn held_optional_chain_propagates_non_empty_local_narrow_ref_and_widens_nested_error_types() {
    use interpreter::{Ident, TypedExpr, TypedExprKind, TypedStmt, TypedStmtKind};
    use submilli_front_end::narrowing::{BindingId, PathElem, ReferencePath, ScopeId};

    let source = "o?.arr.sub.length;\n";
    let span = |start: u32, end: u32| Span::new(interpreter::FileId(0), start, end).unwrap();
    let span_o = span(0, 1);
    let span_arr = span(0, 6);
    let span_sub = span(0, 10);
    let span_len = span(0, 17);
    let err_arr = Type::Array(Box::new(Type::Error));
    let sub_ty = Type::String;
    let mut tree = TypedAst::new();
    let read_o = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalRef {
                ident: Ident {
                    name: "o".to_string(),
                    span: span_o,
                },
                boxed: false,
            },
            span: span_o,
            ty: Type::union(vec![Type::Number, Type::Undefined]),
        })
        .unwrap();
    let bind = tree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Const {
                name: Ident {
                    name: "#chain_0".to_string(),
                    span: span_o,
                },
                ty: Type::union(vec![Type::Number, Type::Undefined]),
                value: read_o,
                doc: None,
            },
            span: span_o,
        })
        .unwrap();
    let cond = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Boolean(true),
            span: span_o,
            ty: Type::Boolean,
        })
        .unwrap();
    let narrow_path = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::LocalNarrowRef {
                binding: Ident {
                    name: "#narrow_2".to_string(),
                    span: span_arr,
                },
                path: ReferencePath {
                    root: BindingId::Local {
                        name: "#chain_0".to_string(),
                        decl_scope: ScopeId(0),
                    },
                    chain: vec![PathElem::Field("arr".to_string())],
                },
            },
            span: span_arr,
            ty: err_arr.clone(),
        })
        .unwrap();
    let step_sub = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: narrow_path,
                name: Ident {
                    name: "sub".to_string(),
                    span: span_sub,
                },
                private_name: None,
            },
            span: span_sub,
            ty: sub_ty.clone(),
        })
        .unwrap();
    let step_len = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: step_sub,
                name: Ident {
                    name: "length".to_string(),
                    span: span_len,
                },
                private_name: None,
            },
            span: span_len,
            ty: Type::Number,
        })
        .unwrap();
    let absent = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Undefined,
            span: span_len,
            ty: Type::Undefined,
        })
        .unwrap();
    let ternary = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Ternary {
                cond,
                then_: absent,
                else_: step_len,
            },
            span: span_len,
            ty: Type::union(vec![Type::Number, Type::Undefined]),
        })
        .unwrap();
    let seq = tree
        .try_push_expr(TypedExpr {
            kind: TypedExprKind::Sequence {
                stmts: vec![bind],
                result: ternary,
            },
            span: span_len,
            ty: Type::union(vec![Type::Number, Type::Undefined]),
        })
        .unwrap();
    let stmt = tree
        .try_push_stmt(TypedStmt {
            kind: TypedStmtKind::Expr(seq),
            span: span_len,
        })
        .unwrap();
    tree.top_level_statements.push(stmt);

    let entries = entries_by_line(&tree, source);
    let line1 = entries.get(&1).unwrap();
    let find = |text: &str| &line1.iter().find(|e| e.text == text).unwrap().ty;
    assert_eq!(
        *find("o?.arr"),
        Type::union(vec![err_arr, Type::Undefined]),
        "non-empty LocalNarrowRef path on #chain_0 stays authored and widens nested error types with | undefined"
    );
    assert!(is_error_recovery_match(
        "any[] | undefined",
        find("o?.arr"),
        false,
    ));
    assert_eq!(
        *find("o?.arr.sub"),
        Type::union(vec![sub_ty, Type::Undefined]),
        "intermediate step chained onto non-empty LocalNarrowRef path widens with | undefined"
    );
}

#[test]
fn syntactic_diagnostic_codes_are_sorted_and_exclude_semantic_grammar_checks() {
    assert!(
        SYNTACTIC_DIAGNOSTIC_CODES
            .windows(2)
            .all(|pair| pair[0] < pair[1]),
        "SYNTACTIC_DIAGNOSTIC_CODES must be strictly sorted for binary search"
    );
    for syntactic in ["TS1005", "TS1109", "TS1121", "TS6188", "TS6189", "TS17006"] {
        let err = BaselineError {
            line: 1,
            code: syntactic.to_string(),
            message: String::new(),
        };
        assert!(err.is_syntactic(), "{syntactic} should be syntactic");
    }
    for semantic in [
        "TS1029", "TS1117", "TS2322", "TS2427", "TS2457", "TS17009", "TS18048",
    ] {
        let err = BaselineError {
            line: 1,
            code: semantic.to_string(),
            message: String::new(),
        };
        assert!(!err.is_syntactic(), "{semantic} should not be syntactic");
    }
}
