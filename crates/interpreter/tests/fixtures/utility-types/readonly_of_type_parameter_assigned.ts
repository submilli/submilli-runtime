// `Readonly<T>` of a type parameter is assignable to `T` and to `Partial<T>`,
// as in TypeScript.
function thaw<T>(value: Readonly<T>): T { return value; }
function loosen<T>(value: Readonly<T>): Partial<T> { return value; }

function main(): void {
  assert(thaw<{ a: number }>({ a: 1 }).a === 1, "to the parameter");
  assert(loosen<{ a: number }>({ a: 4 }).a === 4, "to its partial");
}
