// expect-error: 'let' declarations must be initialized.
// expect-help: or declare one that starts empty: `let name: T | undefined;`
// Type arguments must start on their type's line, as the `[]` suffix must.
let x: Array
<number> = [1];
function main(): void {}
