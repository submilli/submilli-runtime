// expect-error: cannot spread `Map<string, number>` into an object literal
function main(): void {
  const entries = new Map<string, number>();
  const copy = { ...entries };
  console.log(JSON.stringify(copy));
}
