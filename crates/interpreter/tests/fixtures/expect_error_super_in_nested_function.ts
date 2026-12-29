// expect-error-count: 2
// expect-error: Super calls are not permitted outside constructors or in nested functions inside constructors.
// expect-help: `super(...)` can't be called from a function nested in a constructor
// expect-error: Constructors for derived classes must contain a 'super' call.
// expect-help: a subclass constructor must call `super(...)`
// A `super(...)` inside an arrow may run late or never, so it isn't the
// constructor's call (SUB-1159).
class Base {
  v: number;
  constructor(x: number) {
    this.v = x;
  }
}

class Derived extends Base {
  constructor() {
    const r = (): void => super(1);
  }
}

function main(): void {
  console.log(new Derived().v + 1);
}
