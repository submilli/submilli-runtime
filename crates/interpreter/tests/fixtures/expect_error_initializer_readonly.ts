// expect-error: Cannot assign to 'n' because it is a read-only property.
// expect-help: readonly
function main(): void {
  const value: { readonly n: number } | null = { n: 1 };
  value.n = 2;
}
