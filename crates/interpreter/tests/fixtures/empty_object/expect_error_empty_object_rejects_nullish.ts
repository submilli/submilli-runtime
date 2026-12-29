// expect-error: Type 'null' is not assignable to type '{}'.
// expect-error: Type 'undefined' is not assignable to type '{}'.
// expect-error: Type 'unknown' is not assignable to type '{}'.
// expect-error-count: 3

function main(): void {
  const a: {} = null;
  const b: {} = undefined;
  const value: unknown = 1;
  const c: {} = value;
}
