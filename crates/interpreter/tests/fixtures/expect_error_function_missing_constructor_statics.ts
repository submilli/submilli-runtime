// A plain function lacks `NumberConstructor`'s static properties and methods,
// so it does not satisfy `NumberConstructor`.
// expect-error: Type '(arg0: unknown) => number' is not assignable to type 'NumberConstructor'.
// expect-error-count: 1
function zero(_v: unknown): number {
  return 0;
}

function main(): void {
  const _N: NumberConstructor = zero;
}
