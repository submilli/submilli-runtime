// expect-error: `m` is a method on `CA`, and a union receiver reads only fields
// expect-error: cannot assign to `x` through `CA | CB`: a union receiver has no single field layout to write
// expect-help: `if (v instanceof CA) { v.x = … }`
// expect-error: 'v' is possibly 'null'.
// expect-help: cannot read field `x` on `IA | null`: the receiver can be `null`
// The three things a nominal-union receiver still can't do. Each diagnostic
// names which of them it is — "does not exist" for a member that visibly
// declares the name would send the reader looking for the wrong fix — and the
// write names the narrowing that makes it legal.
class CA {
  x: number = 1;
  m(): number {
    return 1;
  }
}

class CB {
  x: number = 2;
  m(): number {
    return 2;
  }
}

interface IA {
  x: number;
}

function methodOnUnion(v: CA | CB): number {
  return v.m();
}

function writeThroughUnion(v: CA | CB): void {
  v.x = 9;
}

function nullableUnion(v: IA | null): number {
  return v.x;
}

function main(): void {
  assert(methodOnUnion(new CA()) === 1, "unreachable — the program does not compile");
  writeThroughUnion(new CB());
  assert(nullableUnion(null) === 0, "unreachable");
}
