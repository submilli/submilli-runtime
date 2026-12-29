// expect-error: `Color` is an enum type, not a value; use `Color.<variant>`
// expect-help: variants: `Color.Red`, `Color.Blue`
// expect-error: Namespace 'Color' has no exported member 'Green'.
// expect-error: Type 'Red' is not generic.
// expect-help: enum member `Color.Red` is not a generic type
// expect-error: `Color` is an enum type, not a value, so `typeof` has no type to take
// expect-error: Cannot assign to 'Color' because it is an enum.
// expect-error: The right-hand side of an 'instanceof' expression must be either of type 'any', a class, function, or other type assignable to the 'Function' interface type, or an object type with a 'Symbol.hasInstance' method.
// expect-help: `instanceof` requires a class on the right-hand side, but `Color` is not a class
// expect-error: 'Point' only refers to a type, but is being used as a value here.
// expect-help: `instanceof` requires a class on the right-hand side, but `Point` is not a class
// Diagnostics about a local enum or interface use its source name.

function main(): void {
  enum Color { Red, Blue }
  interface Point { x: number; }
  const all = Object.values(Color);
  const green: Color.Green = Color.Red;
  const generic: Color.Red<number> = Color.Red;
  const kind: typeof Color = Color.Red;
  const p: Point = { x: 1 };
  Color = 2;
  const isColor = p instanceof Color;
  const isPoint = p instanceof Point;
}
