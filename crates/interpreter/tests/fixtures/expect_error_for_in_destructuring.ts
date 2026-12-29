// expect-error: The left-hand side of a 'for...in' statement cannot be a destructuring pattern.
// expect-help: use `for (const k in obj)` and read each value with `obj[k]`
// expect-error-count: 4
for (let [a, b] in []) {}
for (let {a, b} in []) {}
for (const [k, v] in { key: 1 }) {}
for (const {k, v} in { key: 1 }) {}
function main(): void {}
