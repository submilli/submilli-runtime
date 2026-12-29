// expect-error: Member 'readonly' implicitly has an 'any' type.
// expect-help: write its type: `name: T`
// expect-error: ';' expected.
// A modifier at the end of a line doesn't modify the member on the next line:
// the line break ends `readonly` as a member of its own, as tsc reads it.
class C {
  readonly
  a: number = 1;
}

function main(): void {}
