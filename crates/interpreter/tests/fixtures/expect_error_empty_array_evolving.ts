// expect-error: cannot infer the type of `values` at this read
// expect-error: Type 'unknown[]' is not assignable to type 'number[]'.
function main(): void {
  const values = [];
  const read = (): number[] => values;
  values.push(1);
  read();
}
