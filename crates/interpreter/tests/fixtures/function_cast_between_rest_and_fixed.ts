// Casts between rest and fixed-arity function types: an adapter casts back to
// the rest function it wraps, and a fixed-arity function is refused.
function main(): void {
  const rawRest = (...xs: number[]): number => xs.reduce((a, b) => a + b, 0);
  const wrappedFixed2: (a: number, b: number) => number = rawRest;
  const erasedWrappedRest: unknown = wrappedFixed2;
  assert(((erasedWrappedRest as (...xs: number[]) => number))(4, 5, 6) === 15);

  const asVariadicFromWrapped: (...xs: number[]) => number = wrappedFixed2 as (
    ...xs: number[]
  ) => number;
  assert(asVariadicFromWrapped(4, 5, 6) === 15);
  const fixedPairFn: (a: number, b: number) => number = (a, b) => a * b;
  let badVariadicDowncastThrew = false;
  try {
    const _bad = fixedPairFn as (...xs: number[]) => number;
  } catch (e) {
    badVariadicDowncastThrew = e instanceof TypeError;
  }
  assert(badVariadicDowncastThrew);
}
