// `object` holds no primitive, `null` or `undefined`, and has no fields of its
// own, as in TypeScript.
// expect-error: Type 'number' is not assignable to type 'object'.
// expect-error: Type 'string' is not assignable to type 'object'.
// expect-error: Type 'null' is not assignable to type 'object'.
// expect-error: Type 'object' is not assignable to type '{ a: number }'.
// expect-error-count: 4
function main(): void {
  const n: object = 1;
  const s: object = "s";
  const z: object = null;
  const o: object = {};
  const shaped: { a: number } = o;
}
