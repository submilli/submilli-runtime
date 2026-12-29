// expect-error: Cannot assign to 'k' because it is a constant.
// expect-help: declare with `let` if reassignment is required: `let k = …;`
function main(): void {
  const k = "";
  const o = { a: 1 };
  for (k in o) console.log(k);
}
