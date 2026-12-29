// expect-error: ')' expected.
// expect-help: `)` follows the update of a `for`: `for (let i = 0; i < n; i++) { … }`
// expect-error: ';' expected.
// expect-help: a second `;` follows the condition of a `for`: `for (let i = 0; i < n; i++) { … }`
// expect-error: Expression expected.
// expect-help: a value belongs here: a literal, a name, a call or an operation
// expect-error-count: 3
// A destructured `for` loop whose header fails to parse reports only parse
// errors, not an internal compiler failure.
function main(): void {
  for (let [i, j] = [0, 6]; i < j; i++ j--) {}
  for (let [k] = [0]; k < 1 k++) {}
}
