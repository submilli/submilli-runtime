// expect-error: Argument of type '2' is not assignable to parameter of type '1 | undefined'.
function main(): void {
  [[[1]]].flat<number[][][]>(2);
}
