// Paths that throw needn't call `super(...)`; every other path does, whether
// the call comes first, after a guard, in a `try`, or in a `for` loop's head.
let built = 0;
class Base {
  v: number;
  constructor(x: number) {
    built++;
    this.v = x;
  }
}

class Guarded extends Base {
  constructor(x: number) {
    if (x < 0) {
      throw new Error("negative");
    }
    super(x);
  }
}

class EitherBranch extends Base {
  constructor(x: number) {
    const doubled = x * 2;
    if (doubled > 10) {
      throw new Error("too big");
    } else {
      super(doubled);
    }
  }
}

class InTry extends Base {
  constructor(x: number) {
    try {
      super(x);
    } catch (e) {
      throw e;
    }
  }
}

class Parenthesized extends Base {
  constructor(x: number) {
    (super(x));
  }
}

class InLoopInitializer extends Base {
  sum: number = 0;
  constructor(x: number) {
    for (super(x); this.sum < x; this.sum++) {}
    this.v += this.sum;
  }
}

class InLoopUpdate extends Base {
  constructor(x: number) {
    let i = 0;
    for (; i < 1; super(x)) {
      i++;
    }
  }
}

let initialized = 0;
function countInitialized(): number {
  initialized++;
  return initialized;
}

class RepeatedInLoopUpdate extends Base {
  own: number = countInitialized();
  constructor() {
    let i = 0;
    for (; i < 2; super(i)) {
      i++;
    }
  }
}

class RepeatedInLoopBody extends Base {
  constructor() {
    while (built < 100) {
      switch (built) {
        default:
          super(1);
      }
    }
    throw new Error("the second call throws first");
  }
}

function failure(build: () => Base): string {
  built = 0;
  try {
    build();
  } catch (e: ReferenceError) {
    return `${e.name}: ${e.message} after ${built}`;
  }
  return "none";
}

class Deferred extends Base {
  read: () => number;
  constructor(x: number) {
    super(x);
    this.read = (): number => this.v;
  }
}

function main(): void {
  assert(new Guarded(3).v === 3, "super after a throwing guard");
  assert(new EitherBranch(4).v === 8, "super in the branch that completes");
  assert(new InTry(5).v === 5, "super in a try whose catch rethrows");
  assert(new Parenthesized(6).v === 6, "a parenthesized super call is a statement");
  assert(new InLoopInitializer(4).v === 8, "super in a loop's initializer");
  assert(new InLoopUpdate(7).v === 7, "super in the update of a loop that runs");
  assert(new Deferred(8).read() === 8, "`this` after the call is readable");
  const again = "ReferenceError: Super constructor may only be called once after 2";
  assert(failure(() => new RepeatedInLoopUpdate()) === again, "super twice in an update");
  assert(initialized === 1, "the fields are initialized once");
  assert(failure(() => new RepeatedInLoopBody()) === again, "super twice in a body");
  assert(failure(() => new InLoopUpdate(1)) === "none", "each instance may call super");
  assert(failure(() => new InLoopUpdate(2)) === "none", "each instance may call super");
  let threw = false;
  try {
    new Guarded(-1);
  } catch (e) {
    threw = true;
  }
  assert(threw, "the guard throws");
}
