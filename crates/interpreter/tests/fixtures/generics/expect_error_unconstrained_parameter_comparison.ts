// expect-error: `<` not defined for `T` and `string`
// expect-error: Operator '<' cannot be applied to types 'T' and 'number'.
// expect-error: Operator '<' cannot be applied to types 'T' and 'U'.
// TypeScript compares an unconstrained type parameter with a string, but not
// with a number or another type parameter.
function withString<T>(value: T, text: string): boolean {
  return value < text;
}

function withNumber<T>(value: T, count: number): boolean {
  return value < count;
}

function withOther<T, U>(value: T, other: U): boolean {
  return value < other;
}

function main(): void {}
