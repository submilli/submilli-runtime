// expect-error: Type '() => void' is not assignable to type '() => number | string'.
// A block body with no `return` returns `undefined` only where the context's
// return type is `undefined` itself, as in TypeScript 5.1; under a union it
// returns `void`, which a `string | number` result doesn't take.
const done: () => undefined = () => {};
const either: (() => void) | (() => string) = () => {};
const value: () => string | number = () => {};

function main(): void {}
