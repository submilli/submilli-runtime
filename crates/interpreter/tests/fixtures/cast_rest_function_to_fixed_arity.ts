// A function with a rest parameter stands for a fixed-arity function type at
// any parameter count (including equal count), packing its rest arguments.
// A cast to a rest function type rejects a fixed-arity function, even where the
// Wasm arities match; JavaScript would call it. A cast of a rest function to a
// rest type, and casts of functions with defaults or captures, still succeed.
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

  const arrow: unknown = (...xs: string[]): number => xs.length;
  assert((arrow as (s: string) => number)("a") === 1, "rest arrow");

  const defaulted: unknown = withDefault;
  assert((defaulted as (a: number, b: number) => number)(1, 2) === 3, "default supplied");
  assert((defaulted as (a: number) => number)(1) === 11, "default omitted");

  const counter = new Counter();
  const capturing: unknown = (x: number): number => counter.add(x);
  assert((capturing as (x: number) => number)(2) === 3, "capturing closure");
}
