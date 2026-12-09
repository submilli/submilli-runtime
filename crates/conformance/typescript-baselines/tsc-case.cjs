// How `tsc` sees a ported case: the options it is checked with, how its lines are
// counted, and the errors it gets. Shared by the baseline writer, the pruner and
// the suite porter, so all three judge a case by the same `tsc`.
const ts = require("./ts-api.cjs");
const fs = require("fs");
const path = require("path");
const { splitCase } = require("./case-files.cjs");

// A `// @name: value` compiler-option line. `option_line` in
// tests/support/case_files.rs must agree with it: the runner maps baseline lines
// back to the case by skipping the same lines.
const OPTION_LINE = /^\s*\/\/\s*@(\w+)\s*:\s*([^\r\n]*)/;

// Fixed Submilli compiler options: strict mode at the newest ECMAScript target
// (where `useDefineForClassFields` is true). Per-case boolean flags such as
// `@noUncheckedIndexedAccess`, `@exactOptionalPropertyTypes`, `@noImplicitAny`,
// and `@strict` are ignored so baselines match Submilli's fixed mode.
function compilerOptions(file, text = fs.readFileSync(file, "utf8")) {
  const options = {
    strict: true,
    target: ts.ScriptTarget.ESNext,
    lib: ["lib.esnext.d.ts", "lib.dom.d.ts"],
    module: ts.ModuleKind.ESNext,
    noEmit: true,
  };
  Object.assign(options, moduleOptions(text));
  return options;
}

/** The first value, lower-cased, of the last `// @name:` option line in `text`
 * for `name` (lower case), as `tsc`'s harness reads it; none if no line sets it. */
function optionValue(text, name) {
  const lines = [...text.matchAll(new RegExp(OPTION_LINE.source, "gm"))].filter(([, key]) => key.toLowerCase() === name);
  return lines.at(-1)?.[2].split(",")[0].trim().toLowerCase();
}

/** The module options of a multi-file case, whose files import each other by
 * relative path with no extension: its `@module`, as upstream checks it, since
 * some module kinds reject `export =` and `import x = require()` that others take.
 * None for a single file. */
function moduleOptions(text) {
  if (!splitCase(text)) return {};
  const name = optionValue(text, "module");
  const kind = Object.entries(ts.ModuleKind).find(([key, value]) => typeof value === "number" && key.toLowerCase() === name)?.[1];
  const module = kind ?? ts.ModuleKind.ESNext;
  return { module, moduleResolution: moduleResolutionFor(module) };
}

function moduleResolutionFor(module) {
  if (module >= ts.ModuleKind.Node16 && module <= ts.ModuleKind.NodeNext) return ts.ModuleResolutionKind.NodeNext;
  const isEcmaScript = module >= ts.ModuleKind.ES2015 && module <= ts.ModuleKind.ESNext;
  return isEcmaScript || module === ts.ModuleKind.Preserve ? ts.ModuleResolutionKind.Bundler : ts.ModuleResolutionKind.Node10;
}

// The 0-based line `pos` is on, counted in `\n`s as the runner counts them.
// `tsc`'s own line map also breaks at U+2028, U+2029 and a lone `\r`.
function lineIndex(sourceFile, pos) {
  return sourceFile.text.slice(0, pos).split("\n").length - 1;
}

/** The program `tsc` checks the case `file` as, given its `text`, and the case's
 * source files in it: one, or one per file of a multi-file case
 * (`case-files.cjs`). Call `dispose()` when done to release the snapshot. */
function caseProgram(file, text = fs.readFileSync(file, "utf8"), options = compilerOptions(file, text)) {
  const resolved = path.resolve(file);
  const files = splitCase(text) ?? [{ fileName: resolved, text }];
  const api = ts.getApi();
  const snapshot = api.createSnapshot({
    fileSystem: ts.createFileSystemWithLib(files.map((f) => [f.fileName, f.text])),
    createPrograms: [{ rootFiles: files.map((f) => f.fileName), compilerOptions: options }],
  });
  const program = snapshot.operation.createdPrograms[0];
  const checker = program.getProject().checker;
  const sourceFiles = files.map((f) => program.getSourceFile(f.fileName));
  return {
    program,
    sourceFiles,
    checker,
    dispose: () => snapshot.dispose(),
  };
}

/** `tsc`'s errors on a program's source files: where each starts, its 1-based
 * line and column, the index of the case's file it is in, code and message. */
function errorsOfProgram(program, sourceFiles) {
  return sourceFiles.flatMap((sourceFile, index) =>
    [
      ...program.getSyntacticDiagnostics(sourceFile.fileName),
      ...program.getSemanticDiagnostics(sourceFile.fileName),
    ]
      .filter((d) => d.category === ts.DiagnosticCategory.Error && d.fileName === sourceFile.fileName)
      .map((d) => ({
        start: d.pos,
        line: lineIndex(sourceFile, d.pos) + 1,
        column: d.startPosition.character + 1,
        file: index,
        code: d.code,
        message: ts.flattenDiagnosticMessageText(d, " "),
      })),
  );
}

/** `tsc`'s errors on the case: where each starts, its 1-based line and column, the
 * index of the case's file it is in, code and message. In a multi-file case,
 * positions in any file are positions in the case. */
function tscErrors(file) {
  const { program, sourceFiles, dispose } = caseProgram(file);
  try {
    return errorsOfProgram(program, sourceFiles);
  } finally {
    dispose();
  }
}

module.exports = { OPTION_LINE, compilerOptions, caseProgram, errorsOfProgram, lineIndex, tscErrors };

// `node tsc-case.cjs <case.ts>` prints its errors as JSON, for callers that check
// many cases at once in child processes.
if (require.main === module) {
  console.log(JSON.stringify(tscErrors(process.argv[2])));
  ts.closeApi();
}
