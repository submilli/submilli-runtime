// expect-error: Generic type 'Box<T>' requires 1 type argument(s).
// Arity is checked on the `extends` clause, not only in use position.
class Box<T> {
  constructor(public value: T) {}
}

class Kid extends Box {
  constructor() {
    super(1);
  }
}

function main(): void {}
