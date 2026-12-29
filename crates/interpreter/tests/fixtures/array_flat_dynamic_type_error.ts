// expect-error: Type '(number | number[] | number[][])[]' is not assignable to type 'number[]'.
function flatten(xs: number[][][], depth: number): number[] {
  return xs.flat(depth);
}
function main(): void {}
