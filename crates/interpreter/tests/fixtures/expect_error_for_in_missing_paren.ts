// expect-error: ')' expected.
// expect-help: a `for…in` loop is written `for (const key in object) { … }`
// expect-error: Expression expected.
function main(): void {
  const o = { a: 1 };
  for (const k in o {
    console.log(k);
  }
}
