// Calling a nullable call-signature interface directly reports the optional-call
// hint (`f?.(…)`).
// expect-error: Cannot invoke an object which is possibly 'undefined'.
// expect-help: the called value has type `BooleanConstructor | undefined`
// expect-error-count: 1
function run(f: BooleanConstructor | undefined): void {
  f(1);
}

function main(): void {
  run(Boolean);
}
