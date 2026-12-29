// expect-error: `parseFloat` is a built-in and can't be declared again
// A module may declare the name in TypeScript.
const parseFloat = 1;

function main(): void {}
