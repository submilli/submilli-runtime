// A function erased to `unknown` and cast to a function type of fewer
// parameters: an adapter back to its original's type, and a function whose
// last parameter has a default.

type Un = (a: number) => number;
type Bin = (a: number, b: number) => number;

function addDefault(x: number, y: number = 100): number {
  return x + y;
}

function main(): void {
  const un: Un = (a) => a * 2;
  const bin: Bin = un;
  const erased: unknown = bin;
  // The adapter `bin` holds wraps `un`, which really takes one argument.
  assert((erased as Un)(4) === 8, "cast an adapter back to the original's type");
  // Through adapters, a function still gets every argument it is passed:
  // `addDefault`'s second parameter takes the index, not its default.
  const narrowed = (addDefault as unknown) as Un;
  const widened: Bin = narrowed;
  assert(widened(1, 2) === 3, "an adapter of an adapter passes every argument");
  assert([1, 2].map(narrowed).join(",") === "1,3", "a host callback gets every argument");
  assert(Array.from([1, 2], narrowed).join(",") === "1,3", "so does Array.from's map function");
}
