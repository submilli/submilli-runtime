// expect-error: Type 'string' is not assignable to type 'number'.
function main(): void {
  const values: number[] = [...new Set<string>(["a"])];
}
