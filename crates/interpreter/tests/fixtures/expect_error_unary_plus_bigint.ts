// JavaScript's unary `+` throws a TypeError on a bigint, so it is rejected (tsc:
// TS2736), alone or in a union. Unary `-` negates a bigint.
// expect-error-count: 2
// expect-error: Operator '+' cannot be applied to type 'bigint'.
// expect-help: unary `+` not defined for `bigint`
// expect-help: `Number(b)` converts it
// expect-error: Operator '+' cannot be applied to type 'number | bigint'.
// expect-help: unary `+` not defined for `number | bigint`
function main(): void {
  const b: bigint = 5n;
  const n = +b;
  const u: number | bigint = Math.random() > 2 ? 1 : 2n;
  const m = +u;
  const neg: bigint = -b;
}
