// `bigint` is wider than `1n`, as in TypeScript (TS2322).
// expect-error: Type 'bigint' is not assignable to type '1n'.

function main(): void {
  const b: bigint = BigInt.fromString("1");
  const one: 1n = b;
  console.log(one);
}
