// expect-error: 'readonly' modifier cannot appear on a constructor declaration.
// expect-error: Expression expected.
class C {
  readonly constructor() {}
}
function main(): void {}
