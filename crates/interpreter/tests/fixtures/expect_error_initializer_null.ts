// expect-error: Property 'n' does not exist on type 'never'.
// expect-help: always null
function main(): void {
  const value: { n: number } | null = null;
  console.log(value?.n);
}
