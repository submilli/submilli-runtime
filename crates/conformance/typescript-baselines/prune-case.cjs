// Prunes a ported case down to what Submilli supports, keeping the rest: each pass
// blanks the statements holding our errors that lack support, the uses `tsc` then
// rejects, and, given the codes upstream's baselines report, each statement where
// `tsc` reports one they don't, until none are left. ../typescript/README.md#pruning
// has the rules.
//
// Usage: node prune-case.cjs <typescript_case_errors> <ported case.ts> [<codes>]
// where <codes> lists the error codes `tsc` may report on the case, comma-separated
// (`2322,2339`), and may be empty.
// Build the first with `cargo build --release -p conformance --example
// typescript_case_errors`; it lands in target/release/examples/. The case is
// rewritten in place, and a JSON summary printed.
const ts = require("./ts-api.cjs");
const fs = require("fs");
const { spawnSync } = require("child_process");
const { tscErrors, OPTION_LINE } = require("./tsc-case.cjs");
const { splitCase } = require("./case-files.cjs");

const CHECK_TIMEOUT_MS = 20_000;
const MAX_PASSES = 40;
const MARKERS = ["/*pruned*/", "/**/"];
// The value `port-case.cjs` gives a binding that had none.
const PLACEHOLDER = "= null as unknown as (";

function main() {
  const [caseErrors, file, codes] = process.argv.slice(2);
  if (!caseErrors || !file) {
    console.error("usage: node prune-case.cjs <typescript_case_errors> <ported case.ts> [<codes>]");
    process.exit(2);
  }
  const expectedCodes = codes === undefined ? null : new Set(codes.split(",").filter(Boolean).map(Number));
  console.log(JSON.stringify(prune(caseErrors, file, expectedCodes)));
}

/** Prunes the ported case `file`. With `expectedCodes`, the codes of the errors
 * upstream's baselines report, a statement where `tsc` reports another is pruned
 * too: the port caused that error, as when `var` becoming `let` makes a hoisted read
 * one before its declaration, or strictness makes an unannotated parameter `any`,
 * so the statement checks the port rather than what the case is about. */
function prune(caseErrors, file, expectedCodes = null) {
  const original = fs.readFileSync(file, "utf8");
  const originalTscErrors = new Set(tscErrors(file).map(errorKey));
  let text = original;
  let passes = 0;
  // What drove the pruning: each of our errors that lacked support, with the code it
  // was on, in the order they came up.
  const lacking = new Map();
  // Each error the port caused, by code, with the code it was on, and the codes of
  // those left outside every statement, which pruning can't take out.
  const portCaused = new Map();
  let unprunable = [];
  const finish = (error) => ({
    file,
    passes,
    error,
    codeLinesBefore: codeLines(original),
    codeLinesAfter: codeLines(text),
    lacking: [...lacking.values()],
    portCaused: [...portCaused.values()],
    unprunable,
  });
  const codeOn = (line) => (text.split("\n")[line - 1] ?? "").trim();
  for (; passes < MAX_PASSES; passes++) {
    const found = errorsToPrune(caseErrors, file, text, originalTscErrors, expectedCodes);
    if (found.error) return finish(found.error);
    for (const { line, message } of found.lacking) {
      const key = `${message}\n${codeOn(line)}`;
      if (!lacking.has(key)) lacking.set(key, { message, code: codeOn(line) });
    }
    for (const { line, code } of found.portCaused) {
      if (!portCaused.has(code)) portCaused.set(code, { code: `TS${code}`, on: codeOn(line) });
    }
    // A `tsc` error the port caused goes with its statement, and is otherwise left:
    // the recovery `rangesToBlank` falls back on is for errors our parser reports.
    const portErrors = found.portCaused.map((e) => ({ offset: e.start, file: e.file, statementOnly: true }));
    const errors = [...found.errors, ...portErrors];
    if (!errors.length) return finish(null);
    const offsets = errors.map((e) => e.offset).join(", ");
    const ranges = rangesToBlank(fileOfError(file, text), errors);
    if (!ranges.length && !found.errors.length) {
      unprunable = [...new Set(found.portCaused.map((e) => `TS${e.code}`))];
      return finish(null);
    }
    if (!ranges.length) return finish(`nothing to prune at offsets ${offsets}`);
    const previousText = text;
    for (const range of ranges) text = blank(text, range);
    if (text === previousText) return finish(`pruning changed nothing at offsets ${offsets}`);
    fs.writeFileSync(file, text);
  }
  return finish(`still pruning after ${MAX_PASSES} passes`);
}

/** Where each of our errors that lacks support is and each `tsc` error pruning
 * caused, as `{ offset, file }`, the file being the index of the case's file it is
 * in; and the `tsc` errors the port caused (`portCausedErrors`). */
function errorsToPrune(caseErrors, file, text, originalTscErrors, expectedCodes) {
  const ours = ourErrors(caseErrors, file);
  if (ours.error) return ours;
  const tsc = tscErrors(file);
  const tscRejects = new Set(tsc.map((e) => e.line));
  // An error about a feature we may lack is a type error where `tsc` rejects the
  // line too, and the feature we lack where it doesn't.
  const lacking = ours.errors.filter((e) => e.kind === "unsupported" || (e.kind === "unclear" && !tscRejects.has(e.line)));
  const errors = lacking.map((e) => ({ offset: offsetOf(text, e.line, e.column), file: e.file }));
  for (const e of tsc) {
    if (!originalTscErrors.has(errorKey(e))) errors.push({ offset: e.start, file: e.file });
  }
  return { errors, lacking, portCaused: portCausedErrors(tsc, originalTscErrors, expectedCodes) };
}

/** The `tsc` errors the port caused: on the case as ported, before pruning (the
 * keys in `originalTscErrors`), with a code not in `expectedCodes`. None when
 * `expectedCodes` is null. */
function portCausedErrors(tsc, originalTscErrors, expectedCodes) {
  if (!expectedCodes) return [];
  return tsc.filter((e) => originalTscErrors.has(errorKey(e)) && !expectedCodes.has(e.code));
}

function ourErrors(caseErrors, file) {
  const run = spawnSync(caseErrors, [file], { encoding: "utf8", timeout: CHECK_TIMEOUT_MS });
  if (run.error) return { error: `typescript_case_errors: ${run.error.message}` };
  if (run.status !== 0) return { error: `typescript_case_errors failed: ${run.stderr.slice(0, 200)}` };
  const errors = run.stdout
    .split("\n")
    .filter(Boolean)
    .map((row) => {
      const [line, column, file, kind, message] = row.split("\t");
      return { line: Number(line), column: Number(column), file: Number(file), kind, message };
    });
  return { errors };
}

/** What tells a `tsc` error from the others: blanking keeps lines in place. */
function errorKey(e) {
  return `${e.line}:${e.code}:${e.message}`;
}

/** The offset of a 1-based line and UTF-16 column, counting lines by `\n` as we do. */
function offsetOf(text, line, column) {
  let start = 0;
  for (let l = 1; l < line; l++) start = text.indexOf("\n", start) + 1;
  return start + column - 1;
}

/** For the case `file` whose text is `text`, a function from an error's
 * `{ offset, file }` (`file` being a file index) to the case file it is in:
 * `{ sourceFile, start, end, offset }`, the file parsed and the offsets it owns. A multi-file case's
 * files keep their offsets in the case, so what is blanked in one is blanked at the
 * same offsets in the case. */
function fileOfError(file, text) {
  const files = splitCase(text);
  if (!files) {
    const sourceFile = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true);
    return ({ offset }) => ({ sourceFile, start: 0, end: text.length, offset });
  }
  const parsed = files.map((f) => ({
    sourceFile: ts.createSourceFile(f.fileName, f.text, ts.ScriptTarget.Latest, true),
    start: f.start,
    end: f.end,
  }));
  return ({ offset, file: index }) => ({ ...parsed[index], offset });
}

/** The ranges to blank for errors at `errors`, each `{ offset, file,
 * statementOnly? }`, deduplicated, right to left so blanking one leaves the offsets of the rest in
 * place. An outer statement's blank covers any inner one. Each is `{ start, end,
 * body }`, `body` being what `blank` leaves in its place. `fileAt` gives the file
 * an error is in (`fileOfError`). A range never leaves the offsets its file owns:
 * a statement a file leaves unfinished runs on over the lines of the files after
 * it, which are blank in it. */
function rangesToBlank(fileAt, errors) {
  const ranges = new Map();
  const add = (file, range) => {
    const end = Math.min(range.end, file.end);
    if (range.start < end) addRange(ranges, { ...range, end });
  };
  const files = errors.map(fileAt);
  for (const file of files) {
    const unit = statementWithCodeAt(file.sourceFile, file.offset);
    if (unit) add(file, statementRange(file.sourceFile, unit));
  }
  // An error outside every statement with code, such as one at `main` after a
  // statement our parser couldn't finish, often goes once what caused it is pruned.
  // Only when no error is in one is it pruned by itself, unless it is
  // `statementOnly`.
  if (!ranges.size) {
    files.forEach((file, i) => {
      if (errors[i].statementOnly) return;
      for (const range of recoveryRanges(file.sourceFile, file.offset)) add(file, range);
    });
  }
  const sorted = [...ranges.values()].sort((a, b) => b.start - a.start);
  return sorted.filter((u) => !sorted.some((outer) => outer !== u && outer.start <= u.start && u.end <= outer.end));
}

function addRange(ranges, range) {
  ranges.set(`${range.start}:${range.end}`, range);
}

/** The statement holding `offset`, unless it is a blank an earlier pass left in a
 * list of statements. An empty body, such as `if (a) ;`, is the statement's. */
function statementWithCodeAt(sourceFile, offset) {
  const unit = statementAt(sourceFile, offset);
  if (!unit) return null;
  return ts.isEmptyStatement(unit) && isListMember(unit) ? null : unit;
}

function isListMember(statement) {
  return isBlockMember(statement) || ts.isCaseOrDefaultClause(statement.parent);
}

function isBlockMember(statement) {
  const parent = statement.parent;
  return ts.isBlock(parent) || ts.isSourceFile(parent) || ts.isModuleBlock(parent);
}

/** The range blanking `unit` takes, widened to what must go with it. */
function statementRange(sourceFile, unit) {
  let widened = unit;
  for (let previous = null; widened !== previous; ) {
    previous = widened;
    widened = widenForBody(sourceFile, widenForJumps(widened));
  }
  return { start: widened.getStart(sourceFile), end: widened.end, body: needsStatement(widened) ? "{}" : ";" };
}

/** What to blank for an error where `tsc`'s parse has no statement with code: the
 * comment it is on, else the tokens `tsc` skipped around it, else the statement
 * before it. A parser reports an error at the token after what it couldn't parse,
 * such as a blank pruning left or `main`, and recovers by skipping tokens between
 * statements. */
function recoveryRanges(sourceFile, offset) {
  const statements = enclosingStatements(sourceFile, offset);
  const before = statements.filter((s) => s.end <= offset).at(-1);
  // The statement holding `offset`, such as `main` or a blank, else the next one.
  const after = statements.find((s) => s.end > offset);
  const gapStart = before?.end ?? statements.pos;
  // At the top level, tokens after the last statement, such as an unterminated
  // comment swallowing `main`, run to the end of the text.
  const isTopLevel = statements === sourceFile.statements;
  const gapEnd = after?.getStart(sourceFile) ?? (isTopLevel ? sourceFile.text.length : statements.end);
  const tokens = gapTokens(sourceFile.text, gapStart, gapEnd);
  // Such as `tsc`'s error on a `@ts-expect-error` whose statement pruning took. Not
  // an option line, which sets how the case is checked: an error there, such as our
  // circular import's, is about the case as a whole.
  const comment = tokens.find((t) => t.isComment && !t.isMarker && !t.isOption && t.start <= offset && offset < t.end);
  if (comment) return [comment];
  const skipped = tokens.filter((t) => !t.isComment || t.isUnterminated);
  if (skipped.length) return skipped;
  // A blank there means the statement before was blanked already and the error
  // stayed, so it isn't that statement's. A block left open, as `tsc` reads it,
  // holds the rest of the case.
  if (!before || ts.isEmptyStatement(before)) return [];
  if (!isPrunable(before) && !ts.isBlock(before)) return [];
  return [statementRange(sourceFile, before)];
}

/** The statements of the innermost block, clause or file around `offset`. */
function enclosingStatements(sourceFile, offset) {
  let found = sourceFile.statements;
  const visit = (node) => {
    if (offset < node.pos || offset >= node.end) return;
    // An error at a block's opening `{` is about the code around the block.
    if (node !== sourceFile && node.statements && node.getStart(sourceFile) < offset) found = node.statements;
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return found;
}

/** The comments and tokens in `text[start..end)`, outside every statement. A token
 * there is one `tsc` skipped to recover. An unterminated comment covers its first
 * line: the rest runs to the end of the case and holds the `main` the port
 * appended. */
function gapTokens(text, start, end) {
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, /* skipTrivia */ false, ts.LanguageVariant.Standard, text);
  scanner.resetTokenState(start);
  const tokens = [];
  for (let kind = scanner.scan(); kind !== ts.SyntaxKind.EndOfFileToken && scanner.getTokenStart() < end; kind = scanner.scan()) {
    const tokenStart = scanner.getTokenStart();
    const isComment = kind === ts.SyntaxKind.SingleLineCommentTrivia || kind === ts.SyntaxKind.MultiLineCommentTrivia;
    if (!isComment && isTrivia(kind)) continue;
    const isUnterminated = isComment && scanner.isUnterminated();
    const lineEnd = text.indexOf("\n", tokenStart);
    const tokenEnd = isUnterminated && lineEnd !== -1 ? lineEnd : scanner.getTokenEnd();
    const isMarker = isComment && MARKERS.includes(text.slice(tokenStart, scanner.getTokenEnd()));
    const isOption = isComment && OPTION_LINE.test(text.slice(tokenStart, scanner.getTokenEnd()));
    // A token goes for `;`, keeping the statements `tsc` read either side of it apart.
    // A comment separates nothing, and a statement in its place would, such as
    // between an overload and its implementation.
    const body = isComment && !isUnterminated ? "" : ";";
    tokens.push({ start: tokenStart, end: Math.min(tokenEnd, end), body, isComment, isUnterminated, isMarker, isOption });
  }
  return tokens;
}

function isTrivia(kind) {
  return kind >= ts.SyntaxKind.FirstTriviaToken && kind <= ts.SyntaxKind.LastTriviaToken;
}

/** The innermost statement containing `offset`, other than `main`. */
function statementAt(sourceFile, offset) {
  let found = null;
  const visit = (node) => {
    if (offset < node.getStart(sourceFile) || offset >= node.end) return;
    if (isPrunable(node)) found = node;
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return found;
}

function isPrunable(node) {
  if (!ts.isStatement(node) || ts.isBlock(node)) return false;
  return !(ts.isFunctionDeclaration(node) && node.name?.text === "main");
}

/** `unit`, or, when it holds a jump out of it, the statement holding its enclosing
 * function, else its top-level statement. A function's own jumps stay inside it. */
function widenForJumps(unit) {
  if (ts.isFunctionLike(unit)) return unit;
  const jumps = jumpsOut(unit);
  if (!jumps.length) return unit;
  if (jumps.some((j) => ts.isReturnStatement(j) || ts.isThrowStatement(j))) {
    const enclosingFunction = ancestor(unit, ts.isFunctionLike);
    return enclosingFunction ? (statementHolding(enclosingFunction) ?? unit) : topLevelStatement(unit);
  }
  // Only a `break` or `continue` leaves it: the loop, `switch` or label it leaves
  // goes, and is checked in turn.
  const targets = jumps.map(jumpTarget);
  return targets.reduce((outer, t) => (t.pos < outer.pos ? t : outer));
}

function topLevelStatement(unit) {
  let topLevel = unit;
  for (let node = unit.parent; node && !ts.isSourceFile(node); node = node.parent) {
    if (isPrunable(node)) topLevel = node;
  }
  return topLevel;
}

/** `unit`, or its enclosing statement when `unit` is a body too short to leave `{}` in. */
function widenForBody(sourceFile, unit) {
  const fitsBraces = firstLineLength(sourceFile.text.slice(unit.getStart(sourceFile), unit.end)) >= "{}".length;
  if (!needsStatement(unit) || fitsBraces) return unit;
  const outer = ancestor(unit, isPrunable);
  return outer ? widenForBody(sourceFile, outer) : unit;
}

function statementHolding(node) {
  return isPrunable(node) ? node : ancestor(node, isPrunable);
}

function ancestor(node, test) {
  for (let up = node.parent; up; up = up.parent) if (test(up)) return up;
  return undefined;
}

/** The jumps within `unit` that leave it. A nested function's jumps are its own. */
function jumpsOut(unit) {
  const jumps = [];
  const visit = (node) => {
    if (node !== unit && ts.isFunctionLike(node)) return;
    if (ts.isReturnStatement(node) || ts.isThrowStatement(node)) jumps.push(node);
    else if (ts.isBreakOrContinueStatement(node) && !isWithin(jumpTarget(node), unit)) jumps.push(node);
    ts.forEachChild(node, visit);
  };
  visit(unit);
  return jumps;
}

/** The statement a `break` or `continue` leaves: its label's, or else its loop or,
 * for a `break`, its `switch`. */
function jumpTarget(jump) {
  for (let node = jump.parent; node; node = node.parent) {
    if (jump.label) {
      if (ts.isLabeledStatement(node) && node.label.text === jump.label.text) return node;
    } else if (ts.isIterationStatement(node, false) || (ts.isSwitchStatement(node) && ts.isBreakStatement(jump))) {
      return node;
    }
  }
  return jump;
}

function isWithin(node, unit) {
  return node.pos >= unit.pos && node.end <= unit.end;
}

/** Whether blanking `node` must leave a statement behind: the body of an `if` or a
 * loop, or the last clause of a `switch`, can't be empty. */
function needsStatement(node) {
  const parent = node.parent;
  // Our parser skips a lone `;` in a `switch`, where only the last clause needs a body.
  if (ts.isCaseOrDefaultClause(parent)) return parent === parent.parent.clauses.at(-1);
  return !isBlockMember(node);
}

/** Spaces in place of `text[start..end)`, keeping its line breaks, led by a marker
 * where one fits, then `body`: `{}` where a statement is still needed and `;`
 * elsewhere, so the statements either side can't run together without the one
 * between, or nothing in place of a comment. */
function blank(text, { start, end, body }) {
  const gap = text.slice(start, end).replace(/[^\n]/g, " ");
  const marker = MARKERS.find((m) => m.length + body.length <= firstLineLength(gap)) ?? "";
  const head = marker + body;
  return text.slice(0, start) + head + gap.slice(head.length) + text.slice(end);
}

function firstLineLength(text) {
  const newline = text.indexOf("\n");
  return newline === -1 ? text.length : newline;
}

/** Lines with code on them: not only comments, markers or punctuation, and not what
 * the port adds (a placeholder value, or `main`). */
function codeLines(text) {
  return text.split("\n").filter((line) => {
    const code = line
      .replace(/\/\*.*?\*\//g, "")
      .replace(/\/\/.*$/, "")
      .trim();
    if (/^[{}()[\];,\s]*$/.test(code) || code === "function main(): void {}") return false;
    return !code.includes(PLACEHOLDER);
  }).length;
}

module.exports = { rangesToBlank, fileOfError, portCausedErrors };

if (require.main === module) main();
