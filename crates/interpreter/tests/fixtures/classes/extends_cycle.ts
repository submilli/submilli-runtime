// expect-error: 'A' is referenced directly or indirectly in its own base expression.
// expect-error: 'B' is referenced directly or indirectly in its own base expression.
// expect-help: circular inheritance
// expect-error: Class 'B' used before its declaration.
class A extends B {}
class B extends A {}

function main(): void {}
