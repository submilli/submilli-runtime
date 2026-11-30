// SUB-2436: a function with trailing optional parameters held at a function
// type with fewer parameters passes `undefined` (or its default) for each
// omitted trailing parameter, both directly and through union dispatch.
function callOne(f: (s: number) => string): string {
  return f(1);
}

function callTwo(f: (a: number, b: number) => string): string {
  return f(1, 2);
}

function namedOptional(s: number, n?: number): string {
  return `${s}:${n === undefined ? "u" : n}`;
}

function namedUndefinedUnion(s: number, n: number | undefined): string {
  return `${s}:${n === undefined ? "u" : n}`;
}

function namedVoidParam(s: number, _v: void): string {
  return `v:${s}`;
}

function takesObj(a: number, _b: object): number {
  return a;
}

function takesEmpty(a: number, _b: {}): number {
  return a;
}

class GenericBox<T> {
  m(s: number, y: T): string {
    return `${s}:${y === undefined ? "u" : String(y)}`;
  }

  mNoInfer(s: number, y: NoInfer<T>): string {
    return `${s}:${y === undefined ? "u" : String(y)}`;
  }
}

type MaybeTree = { next?: MaybeTree } | undefined;
type StrictTree = { next?: StrictTree };
type RecursiveCallbackTree =
  | {
      visit?: (s: number, t: RecursiveCallbackTree) => string;
    }
  | undefined;
type Wrap<T> =
  | {
      next?: Wrap<T>;
      onValue?: (s: number, x: Wrap<Wrap<T>>) => string;
    }
  | T;

function takesMaybeTree(s: number, t: MaybeTree): string {
  return `${s}:${t === undefined ? "u" : "ok"}`;
}

function takesStrictTree(s: number, _t: StrictTree): string {
  return `${s}`;
}

export function exportedCallOne(f: (s: number) => string): string {
  return f(1);
}

type ReadOne = { f: (s: readonly string[]) => string };
type ReadOpt = { f: (s: readonly string[], n?: number) => string };

function dispatchRead(v: ReadOne | ReadOpt): string {
  return v.f(["x"]);
}

type MaybeReadOne = { f?: (s: readonly string[]) => string };
type MaybeReadOpt = { f?: (s: readonly string[], n?: number) => string };

function dispatchOptionalRead(v: MaybeReadOne | MaybeReadOpt): string {
  return v.f?.(["x"]) ?? "";
}

function main(): void {
  // Contextual trailing optional parameter on an arrow function.
  const g: (s: number, n?: number) => string = (s, n) =>
    `${s}:${n === undefined ? "u" : n}`;
  assert(callOne(g) === "1:u", "contextual optional param gets undefined");
  assert(g(1, 9) === "1:9", "calling with optional arg still passes it");

  // Identity is preserved across the adapter.
  const held: unknown = g;
  const narrowed: (s: number) => string = g;
  const heldNarrowed: unknown = narrowed;
  assert(heldNarrowed === held, "adapter preserves function identity");
  assert(narrowed(5) === "5:u", "adapted variable call");

  // Multiple trailing optional parameters and defaults.
  const multi: (a: number, b?: number, c?: string) => string = (a, b, c) =>
    `${a}|${b === undefined ? "nb" : b}|${c === undefined ? "nc" : c}`;
  assert(callOne(multi) === "1|nb|nc", "multiple omitted trailing optionals");
  assert(callTwo(multi) === "1|2|nc", "partially supplied trailing optionals");

  const withDefault: (s: number, n?: number) => string = (s, n = 42) =>
    `${s}:${n}`;
  assert(callOne(withDefault) === "1:42", "default preserved with contextual optional");

  // Function expression and declared function with trailing optional.
  const fnExpr: (s: number, n?: number) => string = function (s, n) {
    return `${s}:${n === undefined ? "u" : n}`;
  };
  assert(callOne(fnExpr) === "1:u", "function expression contextual optional");
  assert(callOne(namedOptional) === "1:u", "declared function with optional");

  // Explicit `T | undefined` parameter held at trailing-optional type: works
  // across direct calls, statically-proven `as` upcasts, and erased boundaries
  // while preserving `Function.prototype.length === 2`.
  assert(namedUndefinedUnion.length === 2, "required T | undefined param keeps length 2");
  const optFromUnion: (s: number, n?: number) => string = namedUndefinedUnion;
  assert(callOne(optFromUnion) === "1:u", "direct call on T | undefined held at optional");
  assert(exportedCallOne(optFromUnion) === "1:u", "exported erased call on T | undefined");
  const closureCallOne = (f: (s: number) => string): string => f(1);
  assert(closureCallOne(optFromUnion) === "1:u", "closure erased call on T | undefined");
  const upcastOne = optFromUnion as (s: number) => string;
  assert(upcastOne(7) === "7:u", "statically-proven as upcast wraps optional function");
  const arrOfOne: ((s: number) => string)[] = [optFromUnion];
  assert(arrOfOne[0](8) === "8:u", "array erased slot accepts T | undefined at optional");
  const explicitArrow: (s: number, n?: number) => string = (
    s: number,
    n: number | undefined,
  ): string => `${s}:${n === undefined ? "u" : n}`;
  assert(explicitArrow.length === 2, "explicit T | undefined arrow keeps length 2");
  assert(callOne(explicitArrow) === "1:u", "explicit T | undefined arrow called with 1 arg");
  assert(exportedCallOne(explicitArrow) === "1:u", "explicit T | undefined arrow via erased call");

  // `void` trailing parameter accepts `undefined` across erased boundaries.
  const optVoid: (s: number, v?: void) => string = namedVoidParam;
  assert(closureCallOne(optVoid) === "v:1", "void param held at optional via closure");
  const arrVoid: ((s: number) => string)[] = [optVoid];
  assert(arrVoid[0](4) === "v:4", "void param held at optional via array");

  // `object` and `{}` do NOT accept `undefined`: erased cast to fewer params rejects.
  let rejectedObj = false;
  try {
    const uObj: unknown = takesObj;
    const _f = uObj as (a: number) => number;
  } catch (e: TypeError) {
    rejectedObj = e.message.includes("type mismatch");
  }
  assert(rejectedObj, "object param is not treated as accepting undefined");
  let rejectedEmpty = false;
  try {
    const uEmpty: unknown = takesEmpty;
    const _f = uEmpty as (a: number) => number;
  } catch (e: TypeError) {
    rejectedEmpty = e.message.includes("type mismatch");
  }
  assert(rejectedEmpty, "empty object param is not treated as accepting undefined");

  // Builtin static method with trailing `unknown` parameter (`Object.is`).
  const objCtor: { is: (a: unknown, b: unknown) => boolean } = Object;
  const optIs: (a: unknown, b?: unknown) => boolean = objCtor.is;
  const callIsOne = (f: (a: unknown) => boolean): boolean => f(undefined);
  assert(callIsOne(optIs) === true, "builtin Object.is held at optional accepts omission");

  // Generic class method instantiated with `T | undefined` across erased boundaries.
  const gbox = new GenericBox<number | undefined>();
  const extractedM: { m: (s: number, y: number | undefined) => string } = gbox;
  const optGeneric: (s: number, y?: number) => string = extractedM.m;
  assert(closureCallOne(optGeneric) === "1:u", "generic Box<number | undefined>.m via closure");
  const arrGeneric: ((s: number) => string)[] = [optGeneric];
  assert(arrGeneric[0](6) === "6:u", "generic Box<number | undefined>.m via array");
  const extractedNoInfer: { mNoInfer: (s: number, y: number | undefined) => string } = gbox;
  const optNoInfer: (s: number, y?: number) => string = extractedNoInfer.mNoInfer;
  assert(closureCallOne(optNoInfer) === "1:u", "generic NoInfer<T> method via closure");

  // Recursive type alias including `undefined` (`MaybeTree`) vs excluding it (`StrictTree`).
  const optTree: (s: number, t?: MaybeTree) => string = takesMaybeTree;
  assert(closureCallOne(optTree) === "1:u", "recursive alias with undefined via closure");
  assert(exportedCallOne(optTree) === "1:u", "recursive alias with undefined via exported call");
  const arrTree: ((s: number) => string)[] = [optTree];
  assert(arrTree[0](9) === "9:u", "recursive alias with undefined via array");
  let rejectedStrictTree = false;
  try {
    const uTree: unknown = takesStrictTree;
    const _f = uTree as (s: number) => string;
  } catch (e: TypeError) {
    rejectedStrictTree = e.message.includes("type mismatch");
  }
  assert(rejectedStrictTree, "recursive alias without undefined rejects omission");

  // True `Type::AliasRef` inside a recursive alias body and nested generic
  // recursive alias `Wrap<Wrap<number | undefined>>`.
  const cbTree: RecursiveCallbackTree = {
    visit: (s, t) => `${s}:${t === undefined ? "u" : "ok"}`,
  };
  if (cbTree !== undefined && cbTree.visit !== undefined) {
    const optVisit: (s: number, t?: RecursiveCallbackTree) => string = cbTree.visit;
    assert(closureCallOne(optVisit) === "1:u", "in-body recursive AliasRef via closure");
    const arrVisit: ((s: number) => string)[] = [optVisit];
    assert(arrVisit[0](8) === "8:u", "in-body recursive AliasRef via array");
  }
  const wrapped: Wrap<number | undefined> = {
    onValue: (s, x) => `${s}:${x === undefined ? "u" : "ok"}`,
  };
  if (typeof wrapped === "object" && wrapped !== undefined && wrapped.onValue !== undefined) {
    const optOnValue: (s: number, x?: Wrap<Wrap<number | undefined>>) => string =
      wrapped.onValue;
    assert(closureCallOne(optOnValue) === "1:u", "nested generic recursive AliasRef via closure");
    const arrOnValue: ((s: number) => string)[] = [optOnValue];
    assert(arrOnValue[0](7) === "7:u", "nested generic recursive AliasRef via array");
  }

  // Dispatched form: union of object types whose method fields differ by a
  // trailing optional parameter.
  const b: ReadOpt = {
    f: (s, n) => `${s[0]}:${n === undefined ? "u" : n}`,
  };
  const a: ReadOne = {
    f: (s) => `${s[0]}:one`,
  };
  assert(dispatchRead(b) === "x:u", "union field with trailing optional");
  assert(dispatchRead(a) === "x:one", "union field with exact arity");
  assert(dispatchOptionalRead(b) === "x:u", "optional-chain union field with trailing optional");
  assert(dispatchOptionalRead(a) === "x:one", "optional-chain union field with exact arity");
}
