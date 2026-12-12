// Writes the `tsc` baselines the TypeScript conformance runner compares against.
//
// For every ported case under ../typescript it writes, next to the case:
//
// - `<case>.types`: the type `tsc` infers at each expression, in the format of
//   TypeScript's own test harness (src/harness/typeWriter.ts): each source line,
//   then a `>text : type` entry for every expression and binding starting on it.
// - `<case>.errors.txt`: one `file(line,col): error TSn: message` line per error
//   `tsc` reports, when there are any.
//
// The baselines come from running `tsc` on the *ported* case, not from
// TypeScript's recorded baselines for the original: the port gives an unassigned
// variable a value, and that changes what `tsc` infers from it.
//
// Usage: npm ci && node write-baselines.cjs [path substring]
const ts = require("./ts-api.cjs");
const fs = require("fs");
const path = require("path");
const { VIRTUAL_ROOT, moduleOfFileName, relativeSpecifier } = require("./case-files.cjs");
const { OPTION_LINE, caseProgram, errorsOfProgram, lineIndex } = require("./tsc-case.cjs");

const casesDir = path.join(__dirname, "..", "typescript");
function main() {
  const args = process.argv.slice(2);
  const files = args[0] === "--case-list"
    ? require("./case-list.cjs").readCaseList(args[1]).map((rel) => path.join(casesDir, rel))
    : findCases(casesDir).filter((file) => file.includes(args[0] ?? ""));
  try {
    for (const file of files) writeBaselines(file);
  } finally {
    ts.closeApi();
  }
}

function writeBaselines(file) {
  const text = fs.readFileSync(file, "utf8");
  const { program, sourceFiles, checker, dispose } = caseProgram(file, text);
  const base = file.slice(0, -".ts".length);
  try {
    fs.writeFileSync(`${base}.types`, typesBaseline(file, text, sourceFiles, checker));

    const name = path.basename(file);
    const errors = errorsOfProgram(program, sourceFiles).map(
      (e) => `${name}(${e.line},${e.column}): error TS${e.code}: ${e.message}`,
    );
    const errorsPath = `${base}.errors.txt`;
    if (errors.length) fs.writeFileSync(errorsPath, errors.join("\n") + "\n");
    else fs.rmSync(errorsPath, { force: true });
  } finally {
    dispose();
  }
}

/** The baseline of the case `file`, whose text is `text`. A multi-file case has one:
 * each line of a file is a line of the case, so its entries go on that line. */
function typesBaseline(file, text, sourceFiles, checker) {
  const entries = new Map(); // line -> [text, type][]
  for (const sourceFile of sourceFiles) collectEntries(sourceFile, checker, entries);

  const out = [`=== ${path.basename(file)} ===`];
  text.split("\n").forEach((rawLine, i) => {
    const line = rawLine.replace(/\r$/, "");
    // The harness leaves out the `// @option:` lines; so does this.
    if (OPTION_LINE.test(line)) return;
    // Echoes identify source lines, not columns. Keep padding in the source and
    // expression text (including template values), but not at an echo's end.
    out.push(line.trimEnd());
    for (const [text, type] of entries.get(i) ?? []) {
      out.push(`>${text} : ${type}`);
      out.push(`>${" ".repeat(text.length)} : ${"^".repeat(type.length)}`);
    }
    if (entries.has(i)) out.push("");
  });
  return out.join("\n") + "\n";
}

/** Adds the type entries of `sourceFile`'s nodes to `entries`, by line. */
function collectEntries(sourceFile, checker, entries) {
  const candidates = [];
  const visit = (node) => {
    if (isCandidateNode(node)) candidates.push(node);
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  if (!candidates.length) return;

  const primaryTargets = candidates.map((node) =>
    ts.isExpressionWithTypeArgumentsInClassExtendsClause(node.parent) ? node.parent : node,
  );
  const types = checker.getTypeAtLocation(primaryTargets);
  const fallbackIndices = [];
  const fallbackNodes = [];
  for (let i = 0; i < candidates.length; i++) {
    if (primaryTargets[i] !== candidates[i] && (!types[i] || (types[i].flags & ts.TypeFlags.Any))) {
      fallbackIndices.push(i);
      fallbackNodes.push(candidates[i]);
    }
  }
  if (fallbackNodes.length) {
    const fallbackTypes = checker.getTypeAtLocation(fallbackNodes);
    for (let j = 0; j < fallbackIndices.length; j++) {
      types[fallbackIndices[j]] = fallbackTypes[j];
    }
  }

  const flags = ts.TypeFormatFlags.NoTruncation | ts.TypeFormatFlags.AllowUniqueESSymbolType;
  const api = ts.getApi();
  const formatted = api.batch(
    ...types.map((type, i) => checker.typeToString.gen(type, candidates[i].parent, flags)),
  );
  // A module's type names its file by absolute path; make it relative to the case,
  // so the baseline doesn't carry the path of the checkout that wrote it. A
  // multi-file case's files are under a virtual root: relative to the file.
  const checkoutPrefix = `import("${path.dirname(sourceFile.fileName)}/`;
  const virtualRe = new RegExp(`import\\("${VIRTUAL_ROOT}/([^"]*)"`, "g");
  for (let i = 0; i < candidates.length; i++) {
    const node = candidates[i];
    const line = lineIndex(sourceFile, ts.skipTrivia(sourceFile.text, node.pos));
    // A line break becomes a space, where TypeScript's harness drops it, so that
    // `a` ⏎ `>= 1` reads `a >= 1` as the runner reads our side.
    const text = ts.getSourceTextOfNodeFromSourceFile(sourceFile, node).replace(/\r?\n/g, " ");
    const written = formatted[i]
      .replace(virtualRe, (_, to) => `import("${relativeSpecifier(moduleOfFileName(sourceFile.fileName), to)}"`)
      .replaceAll(checkoutPrefix, 'import("./');
    if (!entries.has(line)) entries.set(line, []);
    entries.get(line).push([text, written]);
  }
}

// Mirrors the harness's `writeTypeOrSymbol`: expressions, identifiers, and
// declaration names that are not part of a type or omitted array elements.
function isCandidateNode(node) {
  if (!(ts.isExpressionNode(node) || ts.isIdentifier(node) || ts.isDeclarationName(node))) {
    return false;
  }
  return !(ts.isPartOfTypeNode(node) || ts.isOmittedExpression(node));
}

function findCases(dir) {
  return fs
    .readdirSync(dir, { withFileTypes: true })
    .flatMap((entry) => {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) return findCases(full);
      return entry.name.endsWith(".ts") ? [full] : [];
    })
    .sort();
}

module.exports = { writeBaselines };
if (require.main === module) main();
