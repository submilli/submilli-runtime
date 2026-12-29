// expect-error: Cannot find name 'missing'.
function main(): void {
  const x: typeof missing = 1;
}
