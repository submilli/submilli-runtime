// As in TypeScript, a function declaration's binding cannot be reassigned.
// expect-error: Cannot assign to 'f' because it is a function.
// expect-error-count: 1
function main(): void {
  function f(): void {}
  f = () => {};
}
