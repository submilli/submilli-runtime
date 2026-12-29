// expect-error: Argument of type 'number' is not assignable to parameter of type 'string | RegExp'.
// expect-error: Argument of type 'number' is not assignable to parameter of type 'string | undefined'.
// expect-error-count: 2
function main(): void {
  RegExp(123);
  RegExp("a", 123);
}
