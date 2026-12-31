// A generic call `flatMap`'s callback returns is typed by the elements the
// result is expected to have, so its literals and tuples keep their types.
type Row = { k: string; s: "on" | "off" };
type Shift = { shift: (n: number) => number };

function wrap<T>(value: T): T[] {
  return [value];
}

function pairs(xs: number[]): [number, string][] {
  return xs.flatMap((x) => {
    if (x > 9) return [];
    return ["a", "b"].map((y) => [x, y]);
  });
}

function pick<T>(first: boolean, a: T, b: T): T {
  return first ? a : b;
}

function main(): void {
  const groups = [{ k: "a", ns: [1, 2] }];
  const rows: Row[] = groups.flatMap((g) => g.ns.map((n) => ({ k: g.k, s: n > 1 ? "on" : "off" })));
  assert(rows.map((row) => row.k + row.s).join() === "aoff,aon", "objects with a literal field");

  assert(JSON.stringify(pairs([1, 10])) === '[[1,"a"],[1,"b"]]', "tuples");
  const from: [number, string][] = [1].flatMap((x) => Array.from(["a"], (y) => [x, y]));
  assert(JSON.stringify(from) === '[[1,"a"]]', "tuples of Array.from");
  const wrapped: [number, string][] = [1].flatMap((x) => x > 1 ? [] : wrap([x, "w"]));
  assert(JSON.stringify(wrapped) === '[[1,"w"]]', "tuples of a generic function");
  const explicit = [1].flatMap<[number, string]>((x) => ["a"].map((y) => [x, y]));
  assert(explicit[0][0] === 1 && explicit[0][1] === "a", "an explicit type argument");
  const inner: [number, string][] = [1].flatMap((x) => [2].flatMap((y) => ["a"].map((z) => [x + y, z])));
  assert(JSON.stringify(inner) === '[[3,"a"]]', "a nested flatMap");

  const letters: ("a" | "b")[] = [1, 2].flatMap((x) => [x].map((y) => y > 1 ? "b" : "a"));
  assert(letters.join() === "a,b", "literals");
  const shifts: Shift[] = [1].flatMap((x) => [x].map((y) => ({ shift: (n) => n + y })));
  assert(shifts[0].shift(1) === 2, "a function's parameters");
  const lists: number[][] = [1].flatMap((x) => [x].map((y) => [y, y]));
  assert(JSON.stringify(lists) === "[[1,1]]", "elements that are arrays");
  const picked: [number, string][] = [1, 2].flatMap((x) => pick(x > 1, [[x, "p"]], []));
  assert(JSON.stringify(picked) === '[[2,"p"]]', "a generic function returning its argument");
  const mixed: number[] = [1, 2].flatMap((x) => x > 1 ? x : [5].flatMap((y) => y > 5 ? [] : [x + y]));
  assert(mixed.join() === "6,2", "a flatMap inside one that returns single values");
}
