// A literal typed as an interface checks each field against the interface's
// type, including a field that comes from a spread (TS2322 in TypeScript).
// expect-error: Type 'string' is not assignable to type 'number'.
// expect-error: 'a' is specified more than once, so this usage will be overwritten.
interface Point {
  a: number;
}

function main(): void {
  const s: { a: string } = { a: "x" };
  const p: Point = { a: 1, ...s };
  console.log(p.a);
}
