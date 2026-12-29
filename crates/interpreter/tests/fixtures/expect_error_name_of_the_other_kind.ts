// expect-error-count: 7
// expect-error: 'Shape' only refers to a type, but is being used as a value here.
// expect-error: 'string' only refers to a type, but is being used as a value here.
// expect-error: 'count' refers to a value, but is being used as a type here. Did you mean 'typeof count'?
// expect-help: write `typeof count` for the type of `count`
// expect-error: 'Shape' only refers to a type, but is being used as a namespace here.
// expect-error: Type 'typeof Color' is not a constructor function type.
// expect-error: Value of type 'typeof Point' is not callable. Did you mean to include 'new'?
// expect-help: construct an instance with `new Point(…)`
// expect-error: Cannot assign to 'Red' because it is a read-only property.
// expect-help: `Red` is a variant of enum `Color`
interface Shape { area: number }
enum Color { Red }
class Point { x: number = 1; }
const count = 1;

function takes(a: count): void {}
let nested: Shape.Side;
class Painted extends Color {}

function main(): void {
  const a = Shape;
  const b = string;
  const c = Point();
  Color.Red = 1;
}
