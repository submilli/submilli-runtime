// The combined signature of a union of function types takes only what every
// member accepts: a parameter that is `number` in one member and `string` in
// another accepts nothing, so tsc rejects any argument there.
// expect-error: This expression is not callable.
// expect-help: Each member of the union type '((arg0: number) => void) | ((arg0: string) => void)' has signatures, but none of those signatures are compatible with each other.
// expect-error-count: 1
function either(f: ((a: number) => void) | ((a: string) => void)): void {
  f(1);
}

function main(): void {
  either((a: number) => {});
}
