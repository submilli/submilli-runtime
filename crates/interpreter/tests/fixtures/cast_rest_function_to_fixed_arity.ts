// A function with a rest parameter stands for a fixed-arity function type at
// any parameter count (including equal count), packing its rest arguments.
// A cast to a rest function type takes any function that requires no more than
// the parameters before the rest, and passes the packed arguments on one by one.
// It rejects one that requires more, which a call could leave out; JavaScript
// would call it. Casts of functions with defaults or captures succeed.
function count(...xs: number[]): number {
  return xs.length;
}

function double(a: number): number {
  return a * 2;
}

function withDefault(a: number, b: number = 10): number {
  return a + b;
}

function rejects(cast: () => void): boolean {
  try {
    cast();
  } catch (e: TypeError) {
    return e.message.includes("type mismatch");
  }
  return false;
}

class Counter {
  base: number = 1;
  add(x: number): number {
    return this.base + x;
  }
}

function main(): void {
  const rest: unknown = count;
  assert((rest as (x: number) => number)(1) === 1, "rest to one parameter");
  assert((rest as (x: number, y: number) => number)(1, 2) === 2, "rest to two");
  assert((rest as (...xs: number[]) => number)(1, 2, 3) === 3, "rest to rest");

  const fixed: unknown = double;
  assert(rejects(() => { const f = fixed as (...xs: number[]) => number; }), "fixed to rest");
  const defaultedToRest: unknown = withDefault;
  assert(rejects(() => { const f = defaultedToRest as (...xs: number[]) => number; }), "defaults to rest");

  const defaultedAfterFixed = defaultedToRest as (a: number, ...xs: number[]) => number;
  assert(defaultedAfterFixed(1) === 11 && defaultedAfterFixed(1, 2, 3) === 3, "a default as the rest");
  const onlyFixed = fixed as (a: number, ...xs: number[]) => number;
  assert(onlyFixed(4, 5, 6) === 8, "arguments past the fixed parameters are dropped");
  const allPacked = rest as (a: number, ...xs: number[]) => number;
  assert(allPacked(1, 2, 3) === 3, "rest to a rest after a fixed parameter");
  assert((onlyFixed as unknown as (a: number, b: number) => number)(4, 5) === 8, "and back to fixed");

  const arrow: unknown = (...xs: string[]): number => xs.length;
  assert((arrow as (s: string) => number)("a") === 1, "rest arrow");

  const defaulted: unknown = withDefault;
  assert((defaulted as (a: number, b: number) => number)(1, 2) === 3, "default supplied");
  assert((defaulted as (a: number) => number)(1) === 11, "default omitted");

  const counter = new Counter();
  const capturing: unknown = (x: number): number => counter.add(x);
  assert((capturing as (x: number) => number)(2) === 3, "capturing closure");
}
