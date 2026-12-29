// An argument that neither fits the other candidates nor is their supertype is
// rejected, as in tsc. An object literal does not widen what a non-literal
// argument inferred: it is checked against it. An explicit type argument is
// not a candidate, so nothing widens it.
// expect-error: Argument of type '{ name: string }' is not assignable to parameter of type 'Dog'.
// expect-help: Property 'bark' is missing in type '{ name: string }' but required in type 'Dog'.
// expect-error: Argument of type 'Animal' is not assignable to parameter of type 'Dog'.
// expect-error: Argument of type '"s"' is not assignable to parameter of type '1'.
// expect-error: Property 'bark' does not exist on type 'Animal'.
// expect-error-count: 4
interface Animal {
  name: string;
}

interface Dog extends Animal {
  bark: string;
}

function pick<T>(a: T, b: T): T {
  return b;
}

function main(): void {
  const dog: Dog = { name: "d", bark: "w" };
  const a: Animal = { name: "a" };
  const lit = pick(dog, { name: "z" });
  const explicit = pick<Dog>(dog, a);
  const n = pick(1, "s");
  const widened = pick(dog, a);
  console.log(widened.bark);
}
