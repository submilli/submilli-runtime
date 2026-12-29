// One member is not another, as in TypeScript (TS2322).
// expect-error: Type 'Shape.Circle' is not assignable to type 'Shape.Square'.

enum Shape {
  Circle = 1,
  Square = 2,
}

function main(): void {
  const square: Shape.Square = Shape.Circle;
  console.log(square);
}
