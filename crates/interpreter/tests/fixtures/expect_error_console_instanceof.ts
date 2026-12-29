// expect-error: 'Console' only refers to a type, but is being used as a value here.
// expect-help: `instanceof` requires a class on the right-hand side, but `Console` is not a class
// `Console` is an interface, as in TypeScript's lib, so `instanceof` cannot test it.
function main(): void {
  const value: unknown = console;
  assert(!(value instanceof Console), "unreachable");
}
