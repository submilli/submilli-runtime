// expect-error-count: 4
// expect-error: `instanceof` requires a class on the right-hand side, but `Object` is not a class
// expect-error: `instanceof` requires a class on the right-hand side, but `Array` is not a class
// expect-help: `Array.isArray(x)`
// expect-error: `instanceof` requires a class on the right-hand side, but `make` is not a class
// expect-error: 'Shape' only refers to a type, but is being used as a value here.
// tsc takes the first three as constructors.
interface Shape { area: number }
function make(): void {}

function main(): void {
  const value: unknown = 1;
  const a = value instanceof Object;
  const b = value instanceof Array;
  const c = value instanceof make;
  const d = value instanceof Shape;
}
