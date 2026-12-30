// An object literal assigned to a union of object types may only name a field
// that some member declares. A field spelled as a literal first rules out the
// members whose same field can't hold it, so `c` below is unknown once
// `a: null` has picked the first member, as in tsc. A union with no object
// member has no fields to check, so only the assignment is reported. Each
// unknown field is reported once, even when only some members are weak.
// expect-error: Object literal may only specify known properties, and 'c' does not exist in type '{ a: number } | { b: string }'.
// expect-error: Object literal may only specify known properties, and 'c' does not exist in type '{ a: string; c: number } | { a: null; b: string }'.
// expect-error: Object literal may only specify known properties, and 'c' does not exist in type '{ a?: number } | { b: string }'.
// expect-help: valid fields: `a`, `b`
// expect-error: Object literal may only specify known properties, and 'b' does not exist in type '{ a: string; c: number } | { a: null; b: string }'.
// expect-error: Object literal may only specify known properties, and 'z' does not exist in type '{ a?: number } | { b?: string }'.
// expect-error: Object literal may only specify known properties, and 'z' does not exist in type '{ a: number } | { b: string } | null'.
// expect-error: Object literal may only specify known properties, and 'z' does not exist in type '{ a: number } | { b: string }'.
// expect-error: Object literal may only specify known properties, and 'z' does not exist in type '{ id: number } | Named'.
// expect-help: valid fields: `id`, `name`
// expect-error: Object literal may only specify known properties, and 'w' does not exist in type '{ a: number } | { b: string }'.
// expect-help: remove `w` or rename it to `a`
// expect-error: Type '{ a: number }' is not assignable to type 'number | string'.
// expect-error-count: 10
type AB = { a: number } | { b: string };
type ByNull = { a: null; b: string } | { a: string; c: number };
type Opt = { a?: number } | { b?: string };
type SomeWeak = { a?: number } | { b: string };
interface Named {
  name: string;
}
type NamedOrId = Named | { id: number };

function take(x: AB): void {}

function main(): void {
  const none: AB = { a: 1, c: 4 };
  const pickedByNull: ByNull = { a: null, b: "f", c: 4 };
  const pickedByString: ByNull = { a: "s", b: "f", c: 4 };
  const optional: Opt = { z: 1 };
  const someWeak: SomeWeak = { c: 1 };
  const nullable: AB | null = { a: 1, z: 1 };
  take({ a: 1, w: 2 });
  const nested: { p: AB } = { p: { a: 1, z: 1 } };
  const viaInterface: NamedOrId = { name: "n", z: 1 };
  const primitive: string | number = { a: 1 };
}
