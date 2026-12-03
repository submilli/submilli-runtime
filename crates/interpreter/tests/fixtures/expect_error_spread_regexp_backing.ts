// expect-error: cannot spread `RegExp` into an object literal
function main(): void {
  const original = /a/g;
  original.lastIndex = 1;
  const copy = { ...original };
  console.log(JSON.stringify(copy));
}
