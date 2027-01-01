function callable<F extends (...args: never[]) => unknown>(fn: F): F { return fn; }
function main(): void {
  const fn = callable((value: number): number => value + 1);
  assert(fn(41) === 42, "callable constraint accepts a fixed signature");
}
