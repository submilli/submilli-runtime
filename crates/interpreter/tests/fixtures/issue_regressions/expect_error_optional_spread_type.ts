// expect-error: Type 'number | string' is not assignable to type 'string'.
function main(): void {
  const b: { a?: string } = {};
  const merged = { a: 123, ...b };
  const s: string = merged.a;
}
