// A body returning `unknown` that returns a value on one path and ends without
// a `return` on another yields `undefined` there. So does a closure typed
// `unknown` only by its context.
type Anything = unknown;

function pick(flag: boolean): unknown {
  if (flag) {
    return 1;
  }
}

function aliased(flag: boolean): Anything {
  if (flag) {
    return "x";
  }
}

interface Reader {
  read(flag: boolean): unknown;
}

function viaFinally(flag: boolean): unknown {
  try {
    if (flag) {
      return 9;
    }
  } finally {
    console.log("finally");
  }
}

class Base {
  private n: number = 0;

  read(flag: boolean): unknown {
    if (flag) {
      return true;
    }
  }

  get value(): unknown {
    if (this.n > 0) {
      return this.n;
    }
  }
}

class Derived extends Base {
  read(flag: boolean): unknown {
    if (!flag) {
      return 7;
    }
  }
}

class Holder {
  readonly run: (flag: boolean) => unknown = (flag) => {
    if (flag) {
      return 1;
    }
  };
}

function main(): void {
  assert(pick(false) === undefined);
  assert(pick(true) === 1);
  assert(aliased(false) === undefined);
  assert(aliased(true) === "x");
  assert(viaFinally(false) === undefined);
  assert(viaFinally(true) === 9);

  const base = new Base();
  assert(base.read(false) === undefined);
  assert(base.read(true) === true);
  assert(base.value === undefined);
  const reader: Reader = new Derived();
  assert(reader.read(true) === undefined);
  const derived: Base = new Derived();
  assert(derived.read(true) === undefined);
  assert(derived.read(false) === 7);
  const holder = new Holder();
  assert(holder.run(false) === undefined);
  assert(holder.run(true) === 1);

  const arrow = (flag: boolean): unknown => {
    if (flag) {
      return 2;
    }
  };
  assert(arrow(false) === undefined);
  assert(arrow(true) === 2);
  const partial: (flag: boolean) => unknown = (flag) => {
    if (flag) {
      return "p";
    }
  };
  assert(partial(false) === undefined);
  assert(partial(true) === "p");

  const mapped = [1, 2].map((x): unknown => {
    if (x > 1) {
      return x;
    }
  });
  assert(mapped[0] === undefined);
  assert(mapped[1] === 2);

  function nested(flag: boolean): unknown {
    if (flag) {
      return 3;
    }
    if (!flag) {
      return;
    }
  }
  assert(nested(false) === undefined);
  assert(nested(true) === 3);
}
