// A number literal fits the type of the enum member that holds it, as in
// TypeScript.
enum Shape {
  Circle = 1,
  Square = 2,
}

function main(): void {
  const fromNumber: Shape.Square = 2;
  assert(fromNumber === Shape.Square, "a number literal is the member holding it");
}
