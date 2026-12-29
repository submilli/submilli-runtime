// expect-error: 'const' declarations must be initialized.
// expect-error: ';' expected.
// expect-error: Modifiers cannot appear here.
// expect-help: move this `export` to the top level of the module
// expect-error-count: 3
// A destructuring declarator whose statement fails later (at another declarator,
// or as a nested `export`) reports only that error, not an internal compiler
// failure.
function main(): void {
  const [a] = [1], b;
  const [x] = [1], y = 2 z;
  export const [p] = [1], q = 2;
}
