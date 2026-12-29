type Row = { [key: string]: number };
type MaybeRow = Row | null;
type Numbers = number[];
type Again = Numbers;
type List<T> = T[];
type Pair = [number, string];
type Bytes = Uint8Array;
type Text = string;
type Matches = RegExpExecArray;
type Add = (a: number, b?: number) => number;
type Say = (text: string) => void;
type Rows = List<Row>;
type Tree = { [key: string]: Tree };

let trace = "";
function row(): Row { return { a: 1, b: 2 }; }
function maybeRow(there: boolean): MaybeRow { return there ? row() : null; }
function numbers(): Numbers { return [10, 20]; }
function maybeNumbers(there: boolean): Numbers | undefined { return there ? numbers() : undefined; }
function again(): Again { return [3, 4]; }
function list(): List<string> { return ["x", "y"]; }
function pair(): Pair { return [7, "seven"]; }
function bytes(): Bytes { return new Uint8Array([250, 255]); }
function maybeBytes(there: boolean): Bytes | null { return there ? bytes() : null; }
function text(): Text { return "hey"; }
function maybeText(there: boolean): Text | null { return there ? text() : null; }
function matches(): Matches { return /(b)(c)/.exec("abc")!; }
function add(): Add { return (a: number, b?: number): number => a + (b ?? 100); }
function maybeAdd(there: boolean): Add | null { return there ? add() : null; }
function say(): Say { return (said: string): void => { trace = trace.concat(said); }; }
function rows(): Rows { return [{ k: 5 }, { k: 6 }]; }
function tree(): Tree { return { a: { b: {} } }; }
function key(): string { return "a"; }

function reads(): string {
  const missing = numbers()[5];
  return [
    row()["a"], row()[key()], row().b, numbers()[1], again()[0], list()[1], pair()[0], pair()[1],
    bytes()[0], text()[1], matches()[2], rows()[1]["k"], rows()[0].k,
    Object.keys(tree()["a"]).join(), missing === undefined ? "none" : "some",
  ].join();
}
function chains(): string {
  return [
    maybeRow(true)?.["a"], maybeRow(true)?.b, maybeRow(false)?.["a"] ?? "no", maybeNumbers(true)?.[1],
    maybeNumbers(false)?.[1] ?? "no", maybeBytes(true)?.[1], maybeBytes(false)?.[1] ?? "no",
    maybeText(true)?.[2], maybeText(false)?.[2] ?? "no", maybeAdd(true)?.(1, 2), maybeAdd(false)?.(1, 2) ?? "no",
  ].join();
}
function writes(): string {
  const r = row();
  r["a"] = 5;
  r.c = 6;
  r["a"]++;
  r.b++;
  const n = numbers();
  n[0] = 1;
  n[2] = 30;
  const old = n[1]++;
  const b = bytes();
  b[0] = 257;
  const before = b[1]++;
  return [r.a, r.b, r.c, n.join("/"), old, b[0], b[1], before].join();
}
function calls(): string {
  const sum = add();
  say()("a");
  const speak = say();
  speak("b");
  return [add()(1, 2), sum(1), trace].join();
}
function main(): string { return [reads(), chains(), writes(), calls()].join("|"); }
