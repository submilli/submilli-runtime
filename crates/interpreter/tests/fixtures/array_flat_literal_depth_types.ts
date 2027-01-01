// A literal depth past the nesting flattens it all, one below zero gives the array's
// own element type, and a fraction counts as its whole part.
function main(): void {
  const xs: number[][][] = [[[1, 2]], [[3]]];
  const deep: number[] = xs.flat(21);
  assert(JSON.stringify(deep) === "[1,2,3]", "depth 21");
  const negative: number[][][][] = xs.flat(-1);
  const fractional: number[] = xs.flat(1.5);
  assert(JSON.stringify(negative) === "[[[1,2]],[[3]]]", "negative runtime depth is zero");
  assert(JSON.stringify(fractional) === "[[1,2],[3]]", "fractional runtime depth truncates");
}
