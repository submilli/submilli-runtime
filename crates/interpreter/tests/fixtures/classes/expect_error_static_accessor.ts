// expect-error: static accessors are not supported
// expect-error: Expression expected.
// expect-error: A 'return' statement can only be used within a function body.
class Counter {
  static get limit(): number {
    return 10;
  }
}

function main(): void {}
