// An argument decides a type parameter over the type the call's result is
// expected to have, so a result that then doesn't fit is reported, as in tsc.
// expect-error: Type 'number | null' is not assignable to type 'number'.
// expect-error: Type 'number' is not assignable to type 'string'.
// expect-error: Property 'length' does not exist on type 'number'.
// expect-error: Argument of type '{ first: number }' is not assignable to parameter of type 'Pair<T, U>'.
// expect-error: Argument of type '"s"' is not assignable to parameter of type '1'.
// expect-error: Type '1 | 2' is not assignable to type '1 | string'.
// expect-error-count: 6
interface Pair<T, U> {
  first: T;
  second: U;
}

function test<T>(o: { produce: (n: number) => T; consume: (x: T) => number }): void {}

function second<T, U>(x: Pair<T, U>): U {
  return x.second;
}

function orNull<T>(x: T): T | null {
  return x;
}

function id<T>(x: T): T {
  return x;
}

function first<T>(a: T, b: T): T {
  return a;
}

function main(): void {
  const notNull: number = orNull(5);
  const text: string = id(5);
  test({ produce: (n: number) => n, consume: (x) => x.length });
  const half: { first: number } = { first: 1 };
  second(half);
  // The first argument decides, not the expected `number`, so only the
  // second is reported.
  const n: number = first(1, "s");
  const one: 1 | string = first(1, 2);
}
