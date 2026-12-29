// expect-error: `+` not defined for `string` and `{ a: number } | undefined`
function join(value: { a: number } | undefined): string { return "x" + value; }
function main(): void { join(undefined); }
