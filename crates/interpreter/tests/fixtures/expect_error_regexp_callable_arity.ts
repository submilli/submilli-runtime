// expect-error: Expected 1-2 arguments, but got 0.
// expect-error: Expected 1-2 arguments, but got 3.
// expect-error-count: 2
function main(): void {
  RegExp();
  RegExp("a", "g", "i");
}
