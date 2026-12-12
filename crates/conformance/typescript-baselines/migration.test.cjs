const assert = require("node:assert/strict");
const { test } = require("node:test");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { port } = require("./port-case.cjs");
const { parseCaseList } = require("./case-list.cjs");
const { stageCases, applyStage } = require("./reimport-cases.cjs");
const { excludedDirectory, exclusionBeforePort } = require("./port-suite.cjs");
const { affectedSyntax } = require("./undefined-migration.cjs");
const { trimSourcePadding } = require("./source-padding.cjs");
const ts = require("./ts-api.cjs");

test("staged padding cleanup preserves multiline string and template values", () => {
  const source = '/*pruned*/;   \nconst text = `left   \n${undefined} middle   \nright`;  \nconst continued = "a\\\n  b";   \n';
  const clean = trimSourcePadding(source);
  assert.equal(clean, '/*pruned*/;\nconst text = `left   \n${undefined} middle   \nright`;\nconst continued = "a\\\n  b";\n');
});

test("inventory includes implicit undefined syntax as well as literal undefined", () => {
  const reasons = affectedSyntax("interface I { a?: string; m?(): void } function f(p = 1, q?: number) {} type Pair = [number, string?]; const {a = 1} = {}; void 0;");
  for (const reason of ["optional-property", "optional-method", "parameter-default", "optional-parameter", "optional-tuple", "destructuring-default", "void-expression"]) {
    assert.ok(reasons.has(reason), reason);
  }
});

test("port keeps undefined values, type annotations, inferred returns and template text", () => {
  const source = 'var x: string | undefined = undefined;\nfunction missing() { return undefined; }\nclass Box { value = undefined; opt? = 2; }\nconst text = `${x} undefined var ${undefined}`;\n';
  const actual = port(source, "relative-undefined-port.ts");
  assert.match(actual, /let x: string \| undefined = undefined/);
  assert.match(actual, /function missing\(\): undefined/);
  assert.match(actual, /value: undefined = undefined/);
  assert.match(actual, /opt\?: number = 2/);
  assert.ok(actual.includes('`${x} undefined var ${undefined}`'));
  assert.equal(actual.split("\n").length, source.split("\n").length + 3);
});

test("port keeps null checks strict so tsc never erases null or undefined", () => {
  const source = "// @strict: false\n// @strictNullChecks: false\nvar x: number | undefined = 1;\n";
  const actual = port(source, path.join(os.tmpdir(), "strict-null-port.ts"));
  assert.match(actual, /\/\/ @strict: true/);
  assert.match(actual, /\/\/ @strictNullChecks: true/);
});

test("undefined and void cases are eligible without weakening unrelated exclusions", () => {
  assert.equal(excludedDirectory("types/primitives/undefined/directReferenceToUndefined.ts"), false);
  assert.equal(excludedDirectory("expressions/unaryOperators/voidOperator/void.ts"), false);
  assert.equal(exclusionBeforePort("typeGuardTypeOfUndefined.ts", "const x = undefined;"), null);
  assert.equal(excludedDirectory("types/any/assignment.ts"), true);
  assert.notEqual(exclusionBeforePort("multi.ts", "// @filename: a.js"), null);
});

test("case lists reject escapes and are exact, sorted and deduplicated", () => {
  assert.deepEqual(parseCaseList("# selected\nz.ts\na/b.ts\nz.ts\n"), ["a/b.ts", "z.ts"]);
  for (const bad of ["", "../case.ts", "/case.ts", "a//b.ts", "a/./b.ts", "a\\b.ts", "case.d.ts", "case.js"]) {
    assert.throws(() => parseCaseList(bad));
  }
});

test("staging includes whole and triaged cases; applying preserves triage and unselected adaptations", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "undefined-reimport-test-"));
  try {
    const upstream = path.join(tmp, "upstream");
    const sources = path.join(upstream, "tests/cases/conformance");
    const cases = path.join(tmp, "cases");
    fs.mkdirSync(sources, { recursive: true });
    fs.mkdirSync(cases);
    fs.writeFileSync(path.join(sources, "whole.ts"), "var x = undefined;   \nconst text = `space   `;\n");
    fs.writeFileSync(path.join(sources, "adapted.ts"), "var y = undefined;\n");
    fs.writeFileSync(path.join(cases, "whole.ts"), "let x = null;\n");
    fs.writeFileSync(path.join(cases, "whole.triage"), "line 1 type: artifact original explanation\n");
    fs.writeFileSync(path.join(cases, "adapted.ts"), "// Adapted by hand\nlet y = 1;\n");
    const stage = path.join(tmp, "stage");
    stageCases(upstream, ["whole.ts", "adapted.ts"], stage, undefined, cases);
    assert.equal(fs.readFileSync(path.join(cases, "whole.ts"), "utf8"), "let x = null;\n");
    assert.equal(fs.readFileSync(path.join(stage, "original/whole.triage"), "utf8"), "line 1 type: artifact original explanation\n");
    applyStage(stage, ["whole.ts"], cases);
    assert.match(fs.readFileSync(path.join(cases, "whole.ts"), "utf8"), /let x = undefined/);
    const types = fs.readFileSync(path.join(cases, "whole.types"), "utf8");
    assert.doesNotMatch(types, /[ \t]+$/m);
    assert.ok(types.includes('"space   "'));
    assert.equal(fs.readFileSync(path.join(cases, "whole.triage"), "utf8"), "line 1 type: artifact original explanation\n");
    assert.equal(fs.readFileSync(path.join(cases, "adapted.ts"), "utf8"), "// Adapted by hand\nlet y = 1;\n");
    assert.throws(() => applyStage(stage, ["whole.ts"], cases), /original changed/);
    assert.throws(() => applyStage(stage, ["unknown.ts"], cases), /not staged/);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test("ts-api isPartOfTypeNode and isDeclarationName follow TypeScript positional semantics", () => {
  const source = [
    'import { a as b } from "./mod" with { "type": "json" };',
    'export { b } from "./mod";',
    "namespace A { export namespace B { export class C {} export interface D {} export const v = 1; } }",
    "class Sub extends A.B.C implements A.B.D { #priv = 1; getP() { return [this.#priv, new.target]; } }",
    "interface SubI extends A.B.D {}",
    "type Neg = -1 | -2n | typeof A.B.v;",
    "type Tup = [label: number];",
    "const x = A.B.v as A.B.D;",
    "function destruct([first, second] = [1, 2]) { const o: any = {}; o[first] = second; }",
    "loop: for (;;) { break loop; }",
  ].join("\n");
  const sf = ts.createSourceFile("check.ts", source);
  const nodes = [];
  const visit = (node) => {
    nodes.push(node);
    ts.forEachChild(node, visit);
  };
  visit(sf);

  const textOf = (n) => ts.getSourceTextOfNodeFromSourceFile(sf, n);
  const findAll = (kind, text) => nodes.filter((n) => n.kind === kind && textOf(n) === text);

  // Module specifiers and import attribute keys are never declaration names.
  const specifiers = findAll(ts.SyntaxKind.StringLiteral, '"./mod"');
  assert.equal(specifiers.length, 2);
  for (const spec of specifiers) {
    assert.equal(ts.isDeclarationName(spec), false);
  }
  const importAttrKey = findAll(ts.SyntaxKind.StringLiteral, '"type"')[0];
  assert.equal(ts.isDeclarationName(importAttrKey), false);

  // `b` in `import { a as b }` is the declaration name; `a` (propertyName), `loop`
  // in `break loop`, `this.#priv` access, `new.target`, `label` in `[label: number]`,
  // `o[first]` on assignment LHS, and binding pattern `[first, second]` are not.
  const importSpec = nodes.find((n) => n.kind === ts.SyntaxKind.ImportSpecifier);
  assert.equal(ts.isDeclarationName(importSpec.name), true);
  assert.equal(ts.isDeclarationName(importSpec.propertyName), false);
  const breakStmt = nodes.find((n) => n.kind === ts.SyntaxKind.BreakStatement);
  assert.equal(ts.isDeclarationName(breakStmt.label), false);
  const privDecl = findAll(ts.SyntaxKind.PrivateIdentifier, "#priv").find(
    (n) => n.parent.kind === ts.SyntaxKind.PropertyDeclaration,
  );
  const privAccess = findAll(ts.SyntaxKind.PrivateIdentifier, "#priv").find(
    (n) => n.parent.kind === ts.SyntaxKind.PropertyAccessExpression,
  );
  assert.equal(ts.isDeclarationName(privDecl), true);
  assert.equal(ts.isDeclarationName(privAccess), false);
  const metaProp = nodes.find((n) => n.kind === ts.SyntaxKind.MetaProperty);
  assert.equal(ts.isDeclarationName(metaProp.name), false);
  const namedTuple = nodes.find((n) => n.kind === ts.SyntaxKind.NamedTupleMember);
  assert.equal(ts.isDeclarationName(namedTuple.name), false);
  const elemAssignLhs = nodes.find((n) => n.kind === ts.SyntaxKind.ElementAccessExpression);
  assert.equal(ts.isDeclarationName(elemAssignLhs), false);
  const arrayPattern = nodes.find((n) => n.kind === ts.SyntaxKind.ArrayBindingPattern);
  assert.equal(ts.isDeclarationName(arrayPattern), false);

  // `class Sub extends A.B.C` is a value expression; `implements A.B.D` and `interface SubI extends A.B.D` are types.
  const classExtendsC = findAll(ts.SyntaxKind.Identifier, "C").find((n) => n.parent.kind === ts.SyntaxKind.PropertyAccessExpression);
  assert.equal(ts.isPartOfTypeNode(classExtendsC), false);
  for (const d of findAll(ts.SyntaxKind.Identifier, "D").filter((n) => n.parent.kind !== ts.SyntaxKind.InterfaceDeclaration)) {
    assert.equal(ts.isPartOfTypeNode(d), true);
  }

  // Negative numeric/bigint literal types are inside type nodes; `typeof A.B.v`
  // queries a value so its entity name is not a type node.
  const one = findAll(ts.SyntaxKind.NumericLiteral, "1").find((n) => n.parent.kind === ts.SyntaxKind.PrefixUnaryExpression);
  assert.equal(ts.isPartOfTypeNode(one), true);
  const twoBig = findAll(ts.SyntaxKind.BigIntLiteral, "2n").find((n) => n.parent.kind === ts.SyntaxKind.PrefixUnaryExpression);
  assert.equal(ts.isPartOfTypeNode(twoBig), true);
  const typeofV = findAll(ts.SyntaxKind.Identifier, "v").find((n) => n.parent.kind === ts.SyntaxKind.QualifiedName);
  assert.equal(ts.isPartOfTypeNode(typeofV), false);
  const valueV = findAll(ts.SyntaxKind.Identifier, "v").find((n) => n.parent.kind === ts.SyntaxKind.PropertyAccessExpression);
  assert.equal(ts.isPartOfTypeNode(valueV), false);
});
