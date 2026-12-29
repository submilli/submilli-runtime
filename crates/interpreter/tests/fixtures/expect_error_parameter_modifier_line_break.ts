// expect-error: Parameter 'readonly' implicitly has an 'any' type.
// expect-help: write its type, `readonly: T`, or give it a default value, `readonly = value`
// expect-error: Expression expected.
// A modifier followed by a line break doesn't modify the parameter after it, as
// in TypeScript, so `readonly` here is a parameter name of its own.
class Point {
  constructor(
    readonly
    x: number,
  ) {}
}

function main(): void {}
