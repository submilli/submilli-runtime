// expect-error: 'static' modifier cannot appear on a constructor declaration.
// expect-error: Expression expected.
class Counter {
  static constructor() {}
}

function main(): void {}
