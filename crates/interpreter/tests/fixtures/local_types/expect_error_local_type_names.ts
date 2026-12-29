// expect-error: Property 'a' is missing in type '{ b: number }' but required in type 'Row'.
// expect-help: interface Row {
// expect-error: Property 'Green' does not exist on type 'typeof Color'.
// expect-error: Generic type 'Pair' requires 1 type argument(s).
// expect-error: Generic type 'Box<U>' requires 1 type argument(s).
// expect-help: interface Box<U>
// expect-error-count: 7
// expect-error: Object literal may only specify known properties, and 'b' does not exist in type 'Row'.
// expect-error: Type 'Row' is not assignable to type 'Row'. Two different types with this name exist, but they are unrelated.
// expect-help: two different types here are named `Row`, declared in different scopes
// expect-error: Cannot find name 'Pont'. Did you mean 'Point'?
// expect-help: did you mean `Point`?
// Diagnostics name a local type by its source name, and count only the type
// parameters the source writes.

function main(): void {
  interface Row { a: number; }
  const r: Row = { b: 1 };
  enum Color { Red, Blue }
  const c = Color.Green;
}

interface Row { a: string; }

function shadowed(top: Row): void {
  interface Row { a: number; }
  const r: Row = top;
}

function typo(): void {
  interface Point { x: number; }
  const p: Pont = { x: 1 };
}

function pairs<T>(x: T): void {
  type Pair<U> = [T, U];
  const p: Pair = [x, x];
  interface Box<U> { t: T; u: U; }
  const b: Box = { t: x, u: x };
}
