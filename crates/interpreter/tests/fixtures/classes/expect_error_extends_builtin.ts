// expect-error: a class can only `extends` another class, but `Object` is not a class
// expect-error: a class can only `extends` another class, but `number[]` is not a class
// expect-error: a class can only `extends` another class, but `null` is not a class
// expect-error: 'Point' only refers to a type, but is being used as a value here.
// expect-error: A class cannot extend a primitive type like 'string'. Classes can only extend constructable values.
// expect-help: use `implements` with an interface
// TypeScript lets a class extend `Object`, `Array` and `null`, so those are
// Submilli's rule. An alias and a primitive are errors in TypeScript too.
type Point = { x: number };

class FromObject extends Object {}
class FromArray extends Array<number> {}
class FromNull extends null {}
class FromAlias extends Point {}
class FromPrimitive extends string {}

function main(): void {}
