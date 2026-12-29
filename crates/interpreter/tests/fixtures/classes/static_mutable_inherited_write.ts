class A {
  static x: number = 1;
  static label: string = "base";
  static fn: () => number = () => 1;
}

class B extends A {}

class C extends B {}

class NullableBase {
  static tag: string | null = "ok";
}

class NullableSub extends NullableBase {}

class NullableNumBase {
  static n: number | null = 10;
}

class NullableNumSub extends NullableNumBase {}

class OptBase {
  static opt: number | undefined = 9;
}

class OptSub extends OptBase {}

// Top-level reads and writes on inherited mutable statics (init-guard regression).
class TopBase {
  static n: number = 10;
}

class TopSub extends TopBase {}

function readTopSub(): number {
  return TopSub.n;
}

const topBefore: number = readTopSub();
TopSub.n = TopSub.n + 1;
const topAfter: number = readTopSub();

// Accessing an inherited static before its subclass declaration runs throws ReferenceError.
function readLate(): number {
  return LateSub.v;
}

let lateThrew: boolean = false;
try {
  readLate();
} catch (e) {
  lateThrew = e instanceof ReferenceError;
}

class LateBase {
  static v: number = 5;
}

class LateSub extends LateBase {}

// Reads a value as a plain `number`. In TypeScript, `assert(x === 1)` narrows `x`
// to `1`, so a later `assert(x === 2)` would not compile.
function current(value: number): number {
  return value;
}

function main(): void {
  assert(topBefore === 10);
  assert(topAfter === 11);
  assert(TopBase.n === 10);
  assert(TopSub.n === 11);
  assert(lateThrew);
  assert(LateSub.v === 5);

  assert(A.x === 1 && current(B.x) === 1 && current(C.x) === 1);

  A.x = 2;
  assert(A.x === 2 && B.x === 2 && current(C.x) === 2);

  // Writing through a subclass creates its own property, leaving A.x alone
  // while unwritten descendants (C) inherit from B.
  B.x = 7;
  assert(A.x === 2);
  assert(B.x === 7);
  assert(C.x === 7);

  C.x += 1;
  assert(A.x === 2);
  assert(B.x === 7);
  assert(C.x === 8);

  // Expression-position assignment on inherited static.
  const assigned: number = (B.x = 12);
  assert(assigned === 12);
  assert(B.x === 12);
  assert(A.x === 2);
  assert(C.x === 8);

  A.x = 10;
  assert(A.x === 10);
  assert(B.x === 12);
  assert(C.x === 8);

  // Non-null reference inherited mutable static.
  const inheritedLabel: string = C.label;
  assert(A.label === "base" && B.label === "base" && inheritedLabel === "base");
  B.label = "sub";
  assert(A.label === "base" && B.label === "sub" && C.label === "sub");

  // Writing undefined explicitly creates an own property rather than falling back to base.
  assert(OptBase.opt === 9 && OptSub.opt === 9);
  OptSub.opt = undefined;
  assert(OptBase.opt === 9);
  assert(OptSub.opt === undefined);
  OptBase.opt = 12;
  assert(OptBase.opt === 12);
  assert(OptSub.opt === undefined);

  // Function-typed inherited mutable static field.
  assert(A.fn() === 1 && B.fn() === 1 && C.fn() === 1);
  B.fn = () => 2;
  assert(A.fn() === 1 && B.fn() === 2 && C.fn() === 2);

  // Narrowed read and compound assign of unwritten inherited mutable statics
  // must delegate to the parent slot rather than reading the subclass default.
  if (NullableSub.tag !== null) {
    assert(NullableSub.tag === "ok");
    NullableBase.tag = null;
    assert(NullableSub.tag === null);
  }

  if (NullableNumSub.n !== null) {
    NullableNumSub.n += 5;
  }
  assert(NullableNumSub.n === 15);
  assert(NullableNumBase.n === 10);

  // Parent static write inside a condition expression invalidates descendant
  // static narrowing before the branch runs.
  NullableBase.tag = "ok";
  if (NullableSub.tag !== null && (NullableBase.tag = null) === null) {
    assert(NullableSub.tag === null);
  }
}
