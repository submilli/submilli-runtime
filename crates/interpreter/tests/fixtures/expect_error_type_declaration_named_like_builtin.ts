// A type declaration may not take a built-in type's name, as in TypeScript
// (TS2414, TS2427, TS2457): `class number {}` would read as the built-in in
// some positions and the class in others.
// expect-error: Class name cannot be 'number'.
// expect-error: Interface name cannot be 'string'.
// expect-error: Type alias name cannot be 'boolean'.
// expect-error: Enum name cannot be 'unknown'.
class number {
  x: number = 1;
}
interface string {
  a: number;
}
type boolean = number;
enum unknown {
  A,
}

function main(): void {}
