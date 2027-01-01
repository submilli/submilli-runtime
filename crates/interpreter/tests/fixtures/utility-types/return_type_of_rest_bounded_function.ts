// A type parameter bounded by a rest function type takes a function of fixed
// parameters, and `ReturnType` of it is that function's result.
function call<F extends (...args: never[]) => unknown>(f: F, fallback: ReturnType<F>): ReturnType<F> { return fallback; }

function main(): void {
  const count: number = call(() => 3, 7);
  assert(count === 7, "a function of no parameters");
}
