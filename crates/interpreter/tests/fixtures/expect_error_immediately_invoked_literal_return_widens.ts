// A function literal called on the spot has no contextual signature in tsc, so
// the literal it returns widens: the call is a `string`.
// expect-error: Type 'string' is not assignable to type '"x" | "y"'.
// expect-error-count: 1
function main(): void {
  const picked: "x" | "y" = (() => "x")();
  console.log(picked);
}
