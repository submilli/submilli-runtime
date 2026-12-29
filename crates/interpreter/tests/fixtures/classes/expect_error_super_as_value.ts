// expect-error: 'super' must be followed by an argument list or member access.
// expect-error: `super` is only valid as `super(...)` or `super.method(...)`
// expect-help: a parent method with `super.method(...)`
// TypeScript refuses a bare `super`. It reads `super.count` in a static
// initializer, which Submilli doesn't support.
class Base {
  static count: number = 1;
}

class Derived extends Base {
  static next: number = super.count + 1;

  own(): void {
    const parent = super;
  }
}

function main(): void {}
