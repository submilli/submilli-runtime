// expect-error: Expected 2 arguments, but got 1.
// expect-help: function u(a: number, b: unknown): void
// Only `void` makes a parameter omittable: `unknown` and `undefined` still
// expect an argument, as in TypeScript.
function u(a: number, b: unknown): void {}
function main(): void {
  u(1);
}
