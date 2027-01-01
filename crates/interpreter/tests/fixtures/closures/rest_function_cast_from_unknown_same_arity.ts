// A function with a rest parameter, erased to `unknown` and cast to a
// fixed-arity function type with the same number of parameters, still packs its
// trailing arguments.
function k(a: number, ...r: number[]): number {
  return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
}

function main(): void {
  // Erased casts: unknown -> fixed at same arity, and round-trip back to rest.
  const erased: unknown = k;
  const asFixed = erased as (a: number, b: number) => number;
  assert(asFixed(1, 2) === 103, "cast from unknown to equal-arity fixed packs");
  const erasedAdapted: unknown = asFixed;
  const asFixedAgain = erasedAdapted as (a: number, b: number) => number;
  assert(asFixedAgain(1, 2) === 103, "re-casting adapter stays packed");
  const asRest = erasedAdapted as (a: number, ...r: number[]) => number;
  assert(asRest(1, 2, 3) === 203, "round-trip cast back to rest unwraps adapter");
}
