//! The directives in a fixture's header: the diagnostics it expects, and the
//! capabilities and models its policy denies. The harness's documentation
//! (`fixtures.rs`) describes each of them, and `SUBMILLI_UPDATE_FIXTURES`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use submilli_engine::{Diagnostic, Severity};

const COUNT: &str = "expect-error-count";
const ERROR: &str = "expect-error";
const WARNING: &str = "expect-warning";
const HELP: &str = "expect-help";

/// What a fixture expects, over all of its source files.
#[derive(Default)]
pub struct Expectations {
    files: Vec<SourceFile>,
    count: Option<Count>,
    pub deny_capabilities: Vec<String>,
    pub deny_llm_models: Vec<String>,
    pub deny_embedding_models: Vec<String>,
}

struct SourceFile {
    path: PathBuf,
    source: String,
    expected: Vec<Expected>,
}

/// The `expect-error-count` directive, and where it is.
struct Count {
    file: usize,
    line: usize,
    value: usize,
}

/// An `expect-error` or `expect-warning` directive with the `expect-help`
/// directives that belong to it.
struct Expected {
    severity: Severity,
    message: Needle,
    help: Vec<Needle>,
}

/// A directive's text, and the number of its line.
struct Needle {
    line: usize,
    text: String,
}

/// The files of a fixture with new directives.
pub struct Rewrite {
    pub files: Vec<(PathBuf, String)>,
    /// The lines that went (`-`) and came (`+`), for a reviewer to compare.
    pub changes: String,
}

/// The lines that replace an old one, by file and line number.
type Edits = BTreeMap<(usize, usize), Vec<String>>;

/// An [`Expected`] during a rewrite.
struct Target<'a> {
    file: usize,
    expected: &'a Expected,
    /// The text the directive ends up with.
    message: &'a str,
    /// The diagnostics that replace its stale hints.
    owns: Vec<&'a Diagnostic>,
}

impl Expectations {
    /// Adds the directives of one source file of the fixture.
    pub fn add_source(&mut self, path: &Path, source: &str) -> Result<(), String> {
        let mut expected: Vec<Expected> = Vec::new();
        let header = source.lines().take_while(|line| {
            let line = line.trim_start();
            line.is_empty() || line.starts_with("//")
        });
        for (line, content) in header.enumerate() {
            if let Some(text) = directive(content, COUNT) {
                let value = text
                    .parse()
                    .map_err(|_| format!("invalid {COUNT}: {text:?}"))?;
                let file = self.files.len();
                if self.count.replace(Count { file, line, value }).is_some() {
                    return Err(format!("declare {COUNT} only once per fixture"));
                }
            }
            for (name, severity) in [(ERROR, Severity::Error), (WARNING, Severity::Warning)] {
                if let Some(text) = directive(content, name) {
                    expected.push(Expected {
                        severity,
                        message: needle(name, line, text)?,
                        help: Vec::new(),
                    });
                }
            }
            if let Some(text) = directive(content, HELP) {
                let Some(owner) = expected.last_mut() else {
                    return Err(format!(
                        "move `// {HELP}: {text}` below the {ERROR} or {WARNING} line it belongs to"
                    ));
                };
                owner.help.push(needle(HELP, line, text)?);
            }
            for (name, denied) in [
                ("deny-capability", &mut self.deny_capabilities),
                ("deny-embedding-model", &mut self.deny_embedding_models),
                ("deny-llm-model", &mut self.deny_llm_models),
            ] {
                if let Some(text) = directive(content, name).filter(|text| !text.is_empty()) {
                    denied.push(text.to_string());
                }
            }
        }
        self.files.push(SourceFile {
            path: path.to_path_buf(),
            source: source.to_string(),
            expected,
        });
        Ok(())
    }

    /// `render` shows the diagnostics when one of them, or a missing one, fails
    /// the fixture.
    pub fn check(&self, diags: &[Diagnostic], render: impl Fn() -> String) -> Result<(), String> {
        match self.mismatch(diags) {
            None => Ok(()),
            Some(problem) => Err(format!("{problem}\nactual:\n{}", render())),
        }
    }

    fn mismatch(&self, diags: &[Diagnostic]) -> Option<String> {
        if let Some(Count { value, .. }) = self.count
            && diags.len() != value
        {
            let actual = diags.len();
            return Some(format!("expected {value} diagnostic(s), got {actual}"));
        }
        for expected in self.expected() {
            let text = &expected.message.text;
            let matched: Vec<_> = diags.iter().filter(|d| expected.matches(d)).collect();
            if matched.is_empty() {
                let kind = match expected.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                };
                return Some(format!("no {kind} message contains {text:?}"));
            }
            for hint in &expected.help {
                if !matched.iter().any(|d| hint.is_in_help_of(d)) {
                    return Some(format!(
                        "no help or note of {text:?} contains {:?}",
                        hint.text
                    ));
                }
            }
        }
        diags
            .iter()
            .find(|d| is_error(d) && !self.expected().any(|e| e.matches(d)))
            .map(|d| format!("unexpected error: {}", d.message))
    }

    /// Replaces the `expect-error` and `expect-help` directives that don't match
    /// `diags` with what `diags` says, and gives an error without a directive
    /// one. The count follows a change to the errors.
    ///
    /// Everything else stays as written, and then the fixture still fails: a
    /// person decides what became of an expectation that nothing replaces.
    /// `None` if nothing changes, as for a fixture that expects an error but
    /// compiles, or expects to compile but doesn't.
    pub fn rewrite(&self, diags: &[Diagnostic]) -> Option<Rewrite> {
        if self.expected().any(Expected::is_error) != diags.iter().any(is_error) {
            return None;
        }
        let mut edits = Edits::new();
        let mut targets = self.targets();
        let mut stale: Vec<&mut Target> = targets
            .iter_mut()
            .filter(|t| t.expected.is_error() && !diags.iter().any(|d| t.matches(d)))
            .collect();
        let mut new: Vec<&Diagnostic> = diags
            .iter()
            .filter(|d| is_error(d) && !self.expected().any(|e| e.matches(d)))
            .collect();
        if stale.len() > new.len() {
            // Some of the expected errors are gone, and nothing says which.
            new.clear();
        } else if stale.len() < new.len() {
            // One directive covers every error with its message.
            let mut seen = BTreeSet::new();
            let (first, repeats): (Vec<_>, Vec<_>) =
                new.into_iter().partition(|d| seen.insert(&d.message));
            new = [first, repeats].concat();
        }
        if let Some(count) = &self.count
            && !new.is_empty()
            && count.value != diags.len()
        {
            let old = self.files[count.file].line(count.line);
            let text = with_text(old, COUNT, &diags.len().to_string());
            edits.insert((count.file, count.line), vec![text]);
        }

        let mut new = new.into_iter();
        for (target, diag) in stale.iter_mut().zip(new.by_ref()) {
            target.message = first_line(&diag.message);
            let line = target.expected.message.line;
            let text = with_text(self.files[target.file].line(line), ERROR, target.message);
            edits.insert((target.file, line), vec![text]);
        }
        assign_owners(&mut targets, diags);
        for target in &targets {
            self.rewrite_help(target, diags, &mut edits);
        }
        let mut added: Vec<&str> = Vec::new();
        for diag in new {
            let is_covered = targets.iter().any(|t| t.matches(diag))
                || added.iter().any(|text| diag.message.contains(text));
            if !is_covered {
                added.push(first_line(&diag.message));
            }
        }
        self.add_errors(&added, &mut edits);
        self.apply(&edits)
    }

    /// The hints of `target` that match nothing are replaced, together, by the
    /// help and notes that its other hints leave out.
    fn rewrite_help(&self, target: &Target<'_>, diags: &[Diagnostic], edits: &mut Edits) {
        let matched: Vec<_> = diags.iter().filter(|d| target.matches(d)).collect();
        let (kept, stale): (Vec<&Needle>, Vec<&Needle>) = target
            .expected
            .help
            .iter()
            .partition(|hint| matched.iter().any(|d| hint.is_in_help_of(d)));
        let Some(first) = stale.first() else {
            return;
        };
        let old = self.files[target.file].line(first.line);
        let mut new: Vec<String> = Vec::new();
        for hint in target.owns.iter().flat_map(|d| hints(d)) {
            let text = with_text(old, HELP, first_line(hint));
            if !kept.iter().any(|k| hint.contains(&k.text)) && !new.contains(&text) {
                new.push(text);
            }
        }
        if new.is_empty() {
            return;
        }
        for hint in &stale {
            edits.insert((target.file, hint.line), Vec::new());
        }
        edits.insert((target.file, first.line), new);
    }

    /// Adds a directive for each of `messages` below the last error of the
    /// fixture.
    fn add_errors(&self, messages: &[&str], edits: &mut Edits) {
        if messages.is_empty() {
            return;
        }
        let last = self.files.iter().enumerate().rev().find_map(|(i, file)| {
            let error = file.expected.iter().rev().find(|e| e.is_error())?;
            Some((i, error.help.last().unwrap_or(&error.message).line))
        });
        let Some((file, line)) = last else {
            return;
        };
        let current = self.files[file].line(line).to_string();
        let lines = edits.entry((file, line)).or_insert_with(|| vec![current]);
        lines.extend(messages.iter().map(|text| format!("// {ERROR}: {text}")));
    }

    fn apply(&self, edits: &Edits) -> Option<Rewrite> {
        let mut rewrite = Rewrite {
            files: Vec::new(),
            changes: String::new(),
        };
        for (file, SourceFile { path, source, .. }) in self.files.iter().enumerate() {
            let mut out = String::new();
            for (line, old) in source.split_inclusive('\n').enumerate() {
                let Some(new) = edits.get(&(file, line)) else {
                    out.push_str(old);
                    continue;
                };
                let content = old.trim_end_matches(['\r', '\n']);
                let ending = match &old[content.len()..] {
                    "" => "\n",
                    ending => ending,
                };
                if !new.iter().any(|new| new == content) {
                    rewrite.changes.push_str(&format!("- {content}\n"));
                }
                for new in new {
                    out.push_str(new);
                    out.push_str(ending);
                    if new != content {
                        rewrite.changes.push_str(&format!("+ {new}\n"));
                    }
                }
            }
            if out != *source {
                rewrite.files.push((path.clone(), out));
            }
        }
        (!rewrite.files.is_empty()).then_some(rewrite)
    }

    fn expected(&self) -> impl Iterator<Item = &Expected> {
        self.files.iter().flat_map(|file| &file.expected)
    }

    fn targets(&self) -> Vec<Target<'_>> {
        let files = self.files.iter().enumerate();
        files
            .flat_map(|(file, source)| {
                source.expected.iter().map(move |expected| Target {
                    file,
                    expected,
                    message: &expected.message.text,
                    owns: Vec::new(),
                })
            })
            .collect()
    }
}

/// Diagnostics can share a message, and a short text can match several. Each
/// goes to one of the directives that match it, so that a directive takes the
/// help of its own error: one whose hint it already has, or else one that has
/// none yet. Those with the least choice go first.
fn assign_owners<'a>(targets: &mut [Target<'a>], diags: &'a [Diagnostic]) {
    let mut order: Vec<&Diagnostic> = diags.iter().collect();
    order.sort_by_key(|d| {
        let matching = targets.iter().filter(|t| t.matches(d));
        let has_hint = targets.iter().any(|t| t.matches(d) && t.has_hint_of(d));
        (!has_hint, matching.count())
    });
    for diag in order {
        let matching = targets.iter_mut().filter(|t| t.matches(diag));
        if let Some(target) = matching.min_by_key(|t| (!t.has_hint_of(diag), t.owns.len())) {
            target.owns.push(diag);
        }
    }
}

impl Target<'_> {
    fn matches(&self, diag: &Diagnostic) -> bool {
        diag.severity == self.expected.severity && diag.message.contains(self.message)
    }

    fn has_hint_of(&self, diag: &Diagnostic) -> bool {
        self.expected.help.iter().any(|h| h.is_in_help_of(diag))
    }
}

impl Expected {
    fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    fn matches(&self, diag: &Diagnostic) -> bool {
        diag.severity == self.severity && diag.message.contains(&self.message.text)
    }
}

impl Needle {
    fn is_in_help_of(&self, diag: &Diagnostic) -> bool {
        hints(diag).any(|hint| hint.contains(&self.text))
    }
}

impl SourceFile {
    fn line(&self, line: usize) -> &str {
        self.source.lines().nth(line).unwrap_or_default()
    }
}

fn is_error(diag: &Diagnostic) -> bool {
    diag.severity == Severity::Error
}

/// The help and notes of a diagnostic: what an `expect-help` can match.
fn hints(diag: &Diagnostic) -> impl Iterator<Item = &str> {
    let notes = diag.notes.iter().map(|(_, note)| note.as_str());
    let hints = diag.help.iter().map(String::as_str).chain(notes);
    hints.filter(|hint| !hint.trim().is_empty())
}

fn directive<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (_, text) = line.split_once(&format!("// {name}:"))?;
    Some(text.trim())
}

fn needle(name: &str, line: usize, text: &str) -> Result<Needle, String> {
    if text.is_empty() {
        return Err(format!("`// {name}:` states no text"));
    }
    Ok(Needle {
        line,
        text: text.to_string(),
    })
}

/// `line` with another text for its directive.
fn with_text(line: &str, name: &str, text: &str) -> String {
    let before = line.split(name).next().unwrap_or_default();
    format!("{before}{name}: {text}")
}

/// What a directive, which is one line, can hold of `text`.
fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default().trim_end()
}

#[cfg(test)]
mod tests {
    use submilli_engine::{FileId, Span};

    use super::*;

    fn diagnostic(severity: Severity, message: &str, help: &[&str]) -> Diagnostic {
        Diagnostic {
            severity,
            span: Span::at(FileId(0)),
            message: message.into(),
            help: help.iter().map(ToString::to_string).collect(),
            notes: vec![],
        }
    }

    fn error(message: &str, help: &[&str]) -> Diagnostic {
        diagnostic(Severity::Error, message, help)
    }

    fn read(sources: &[&str]) -> Result<Expectations, String> {
        let mut expectations = Expectations::default();
        for (i, source) in sources.iter().enumerate() {
            expectations.add_source(Path::new(&format!("{i}.ts")), source)?;
        }
        Ok(expectations)
    }

    fn passes(source: &str, diags: &[Diagnostic]) -> bool {
        read(&[source]).is_ok_and(|e| e.check(diags, String::new).is_ok())
    }

    /// The source after an update, which must then match.
    fn updated(source: &str, diags: &[Diagnostic]) -> String {
        let rewrite = read(&[source]).unwrap().rewrite(diags).unwrap();
        let (_, new) = rewrite.files.into_iter().next().unwrap();
        assert!(passes(&new, diags), "{new}");
        assert!(read(&[&new]).unwrap().rewrite(diags).is_none(), "{new}");
        new
    }

    #[test]
    fn directives_match_messages_and_help_apart() {
        let mut diag = error("the message", &["the repair"]);
        diag.notes = vec![(diag.span, "the note".into())];
        let diags = [diag];
        for (directives, expected) in [
            ("// expect-error: message", true),
            ("// expect-error: repair", false),
            ("// expect-warning: message", false),
            ("// expect-error: message\n// expect-help: repair", true),
            ("// expect-error: message\n// expect-help: note", true),
            ("// expect-error: message\n// expect-help: message", false),
            // Every error needs a directive, whatever else is expected.
            ("", false),
            ("// expect-error-count: 1", false),
            // A directive without text states nothing.
            ("// expect-error: message\n// expect-error:", false),
            ("// expect-error: message\n// expect-help:", false),
        ] {
            assert_eq!(passes(directives, &diags), expected, "{directives}");
        }
    }

    #[test]
    fn a_hint_belongs_to_the_line_above_it() {
        let diags = [
            error("first", &["repair one"]),
            error("second", &["repair two"]),
            diagnostic(Severity::Warning, "third", &["repair three"]),
        ];
        for (directives, expected) in [
            (
                "// expect-error: first\n// expect-help: one\n// expect-error: second\n// expect-help: two",
                true,
            ),
            (
                "// expect-error: first\n// expect-help: two\n// expect-error: second\n// expect-help: one",
                false,
            ),
            (
                "// expect-error: first\n// expect-error: second\n// expect-warning: third\n// expect-help: three",
                true,
            ),
            (
                "// expect-error: first\n// expect-error: second\n// expect-warning: third\n// expect-help: two",
                false,
            ),
            // No line above it, though an error offers it.
            (
                "// expect-help: one\n// expect-error: first\n// expect-error: second",
                false,
            ),
        ] {
            assert_eq!(passes(directives, &diags), expected, "{directives}");
        }
        // A line of another file doesn't count either.
        assert!(read(&["// expect-error: first", "// expect-help: one"]).is_err());
    }

    #[test]
    fn the_count_covers_all_diagnostics_and_is_declared_once() {
        let two = "// expect-error-count: 2\n// expect-error: mismatch";
        let diag = error("mismatch", &[]);
        assert!(!passes(two, std::slice::from_ref(&diag)));
        assert!(passes(two, &[diag.clone(), diag]));
        assert!(passes("// expect-error-count: 0", &[]));
        for count in ["nope", "-1", "", "1\n// expect-error-count: 1"] {
            let source = format!("// expect-error-count: {count}");
            assert!(read(&[&source]).is_err(), "{source}");
        }
        let count = "// expect-error-count: 1";
        assert!(read(&[count, count]).is_err());
    }

    #[test]
    fn an_update_replaces_only_what_does_not_match() {
        let source = "\
// Why this fixture exists.
// expect-error-count: 2
// expect-error: kept
//   expect-error: prose, not a directive
// expect-help: short
// expect-error: old words
// expect-help: old repair
// expect-help: old fact
function main(): void {}
// expect-error: below the header
";
        let diags = [
            error("this one is kept", &["a short repair", "another"]),
            error("new words\n  and detail", &["new repair\nin two lines"]),
            error("one more", &["unasked"]),
        ];
        assert_eq!(
            updated(source, &diags),
            "\
// Why this fixture exists.
// expect-error-count: 3
// expect-error: kept
//   expect-error: prose, not a directive
// expect-help: short
// expect-error: new words
// expect-help: new repair
// expect-error: one more
function main(): void {}
// expect-error: below the header
"
        );
        let changes = read(&[source]).unwrap().rewrite(&diags).unwrap().changes;
        assert_eq!(
            changes,
            "\
- // expect-error-count: 2
+ // expect-error-count: 3
- // expect-error: old words
+ // expect-error: new words
- // expect-help: old repair
+ // expect-help: new repair
- // expect-help: old fact
+ // expect-error: one more
"
        );
    }

    #[test]
    fn an_update_gives_each_of_two_equal_messages_its_own_help() {
        let old = "// expect-error: old\r\n// expect-help: a\r\n// expect-error: old\r\n// expect-help: b\r\n";
        let same = [error("m", &["help one"]), error("m", &["help two"])];
        let new = "// expect-error: m\r\n// expect-help: help one\r\n// expect-error: m\r\n// expect-help: help two\r\n";
        assert_eq!(updated(old, &same), new);
        // The same when the messages stay and only the help is new.
        assert_eq!(updated(&old.replace("old", "m"), &same), new);
    }

    #[test]
    fn an_update_pairs_each_error_with_its_own_help() {
        for (source, diags, expected) in [
            // One line covers the repeats of a message, which take no other's place.
            (
                "// expect-error: old m\n// expect-help: fix m\n// expect-error: old n\n// expect-help: fix n\n",
                vec![
                    error("m", &["help m"]),
                    error("m", &["help m"]),
                    error("n", &["help n"]),
                ],
                "// expect-error: m\n// expect-help: help m\n// expect-error: n\n// expect-help: help n\n",
            ),
            // The error whose help still matches keeps its line.
            (
                "// expect-error: m\n// expect-help: two\n// expect-error: m\n// expect-help: old\n",
                vec![error("m", &["fact one"]), error("m", &["fact two"])],
                "// expect-error: m\n// expect-help: two\n// expect-error: m\n// expect-help: fact one\n",
            ),
            // A short text leaves an error to the line that only it matches.
            (
                "// expect-error: possibly\n// expect-error: 'b' is possibly\n// expect-help: old\n",
                vec![
                    error("'b' is possibly null", &["new b"]),
                    error("'a' is possibly null", &["new a"]),
                ],
                "// expect-error: possibly\n// expect-error: 'b' is possibly\n// expect-help: new b\n",
            ),
            // A warning with the same text is not the error's.
            (
                "// expect-error: m\n// expect-help: old\n",
                vec![
                    diagnostic(Severity::Warning, "m", &["warned"]),
                    error("m", &["", "new", "new"]),
                ],
                "// expect-error: m\n// expect-help: new\n",
            ),
            // Two errors without a line, below one without a final newline.
            (
                "// expect-error: m",
                vec![error("m", &[]), error("n", &[]), error("n", &[])],
                "// expect-error: m\n// expect-error: n\n",
            ),
        ] {
            assert_eq!(updated(source, &diags), expected, "{source}");
        }
    }

    #[test]
    fn an_update_leaves_alone_what_nothing_replaces() {
        let fails = error("m", &["help"]);
        let warning = diagnostic(Severity::Warning, "w", &[]);
        for (source, diags) in [
            // Matches already.
            (
                "// expect-error: m\n// expect-help: help\n",
                vec![fails.clone()],
            ),
            // Expects an error, but compiles, with or without a warning.
            ("// expect-error: m\n", vec![]),
            ("// expect-error-count: 1\n// expect-error: m\n", vec![]),
            ("// expect-error: m\n", vec![warning.clone()]),
            // Expects to compile, but doesn't.
            ("function main(): void {}\n", vec![fails.clone()]),
            (
                "// expect-warning: w\n",
                vec![warning.clone(), fails.clone()],
            ),
            // The error, the hint or the warning is gone.
            (
                "// expect-error: m\n// expect-error: gone\n",
                vec![fails.clone()],
            ),
            (
                "// expect-error: m\n// expect-help: help\n// expect-help: gone\n",
                vec![fails.clone()],
            ),
            (
                "// expect-error: m\n// expect-warning: gone\n",
                vec![fails.clone()],
            ),
            // One of two errors is gone, and the other is worded anew: which?
            (
                "// expect-error: a\n// expect-error: b\n",
                vec![fails.clone()],
            ),
            // Only the count is off: a warning, or a repeat, came or went.
            ("// expect-error-count: 0\n", vec![warning.clone()]),
            ("// expect-error-count: 1\n", vec![]),
            (
                "// expect-error-count: 2\n// expect-error: m\n",
                vec![fails],
            ),
        ] {
            let rewrite = read(&[source]).unwrap().rewrite(&diags);
            assert!(rewrite.is_none(), "{source}: {}", rewrite.unwrap().changes);
        }
    }

    #[test]
    fn an_update_leaves_a_warning_line_alone_beside_a_new_error() {
        let source = "// expect-warning: gone\n// expect-error: old\n";
        let rewrite = read(&[source]).unwrap().rewrite(&[error("new", &[])]);
        assert_eq!(
            rewrite.unwrap().files[0].1,
            "// expect-warning: gone\n// expect-error: new\n"
        );
    }

    #[test]
    fn an_update_writes_only_the_file_whose_line_changes() {
        let expectations = read(&[
            "// expect-error: a\n",
            "// expect-error: old\n",
            "let x = 1;\n",
        ]);
        let diags = [error("a", &[]), error("new", &[]), error("more", &[])];
        let rewrite = expectations.unwrap().rewrite(&diags).unwrap();
        assert_eq!(
            rewrite.files,
            [(
                PathBuf::from("1.ts"),
                "// expect-error: new\n// expect-error: more\n".to_string()
            )]
        );
    }
}
