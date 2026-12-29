// A generic function type returning `string` is not assignable to one
// returning `number`.
// expect-error: Type '<U>(arg0: U) => string' is not assignable to type '<U>(arg0: U) => number'.
// expect-error-count: 1
function main(): void {
  const actual: <U>(arg: U) => string = <U,>(arg: U): string => "x";
  const expected: <U>(arg: U) => number = actual;
}
