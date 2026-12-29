// A generic value passed where the call is still inferring its own type
// parameters has no target to instantiate against yet (tsc infers `number`);
// explicit type arguments work.
// expect-error-count: 1
// expect-error: Argument of type '<U>(arg0: U) => U' is not assignable to parameter of type '(arg0: T) => T'.
// expect-help: pass the call's type arguments explicitly
function apply<T>(f: (v: T) => T, v: T): T {
  return f(v);
}
const id = <U,>(x: U): U => x;

function main(): void {
  const ok: number = apply<number>(id, 4);
  const inferred = apply(id, 4);
}
