// expect-error: Operator '>>>' cannot be applied to types 'bigint' and 'bigint'.
// expect-help: `>>>` not defined for `bigint` and `bigint`
// expect-error: Operator '&' cannot be applied to types 'number' and 'bigint'.
// expect-help: `&` not defined for `number` and `bigint`
// expect-error: The '&' operator is not allowed for boolean types. Consider using '&&' instead.
// expect-help: `&` not defined for `boolean` and `boolean`
// expect-error: Type 'bigint' is not assignable to type 'number'.
function main(): void {
  const a = 1n >>> 1n;
  const b = 1 & 1n;
  const c = true & false;
}
