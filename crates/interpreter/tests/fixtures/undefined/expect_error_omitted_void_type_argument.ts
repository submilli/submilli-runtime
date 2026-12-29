// expect-error: Expected 2 arguments, but got 1.
// expect-help: function h<T>(a: number, b: T): void
// A type argument the call itself writes doesn't make a parameter omittable:
// TypeScript checks the call's arity before applying it.
function h<T>(a: number, b: T): void {}
function main(): void {
  h<void>(1);
}
