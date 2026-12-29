// A parameter with a default is already optional, so `?` and `= value` together
// are rejected the same way in a function and in an arrow. Parsing continues.
// expect-error: Parameter cannot have question mark and initializer.
// expect-help: drop the `?`: a parameter with a default is already optional
// expect-error: A rest parameter cannot have an initializer.
// expect-help: omit the `= …`; an unspecified rest defaults to `[]`
// expect-error-count: 3
function declared(a?: number = 1): void {}

const arrow = (b?: number = 2): void => {};

const rest = (...c: number[] = []): void => {};

function main(): void {}
