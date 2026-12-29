// expect-error: Argument of type '"deep"' is not assignable to parameter of type 'number | undefined'.
function main(): void {
  [[1], [2]].flat("deep");
}
