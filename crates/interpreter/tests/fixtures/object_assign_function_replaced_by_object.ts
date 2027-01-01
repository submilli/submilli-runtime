// A function and an object that `Object.assign` writes to one property: the
// later source's value wins, and an optional later source may leave the
// earlier one.
function main(): void {
  const t = Object.assign((n: number): number => n + 1, { label: "x" });
  const replaced = Object.assign({ f: t }, { f: { tag: "a" } });
  assert(replaced.f.tag === "a");
  const absent: { f?: { x: number } } = {};
  const kept = Object.assign({}, { f: (n: number): number => n * 2 }, absent).f;
  if (typeof kept === "function") {
    assert(kept(4) === 8);
  } else {
    assert(false);
  }
  const present = { f: { x: 7 } } as { f?: { x: number } };
  const over: unknown = Object.assign({}, { f: (n: number): number => n }, present).f;
  if (typeof over === "function") {
    assert(false);
  } else {
    assert((over as { x: number }).x === 7);
  }
}
