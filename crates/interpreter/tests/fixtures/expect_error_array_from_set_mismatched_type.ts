// expect-error: no overload of method `from` accepts these arguments
// expect-error: expected `number[]`, got `string[]`
// expect-error-count: 2
// SUB-2694: Array.from(iterable) returns T[], not an unconstrained U[].
function main(): void {
  const ns: number[] = Array.from(new Set<string>(["a"]));
  const xs = Array.from(new Set<string>(["a"]));
  const ys: number[] = xs;
  console.log(ns.length + ys.length);
}
