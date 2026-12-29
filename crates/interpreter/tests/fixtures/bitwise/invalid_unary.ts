// expect-error: 'value' is of type 'unknown'.
// expect-help: cannot apply unary arithmetic to `unknown`
// expect-error: The value 'null' cannot be used here.
// expect-help: unary `~` not defined for `null`
function reject(value: unknown): void { const result = ~value; }
function main(): void { const result = ~null; }
