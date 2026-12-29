// `Map#forEach` passes the value first, then the key.
// expect-error: Type 'string' is not assignable to type 'number'.
// expect-help: parameter `k` is declared `number`, and the expected function type passes it `string`
// expect-error-count: 2
// expect-error: Type 'number' is not assignable to type 'string'.
function main(): void {
  const m = new Map<string, number>();
  m.forEach((v: string, k: number) => {});
}
