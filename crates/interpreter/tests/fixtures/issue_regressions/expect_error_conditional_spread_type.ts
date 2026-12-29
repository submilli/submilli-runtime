// expect-error: Type 'number | string' is not assignable to type 'number'.
function pick(): boolean { return true; }
function main(): void {
  const a = { a: "text" };
  const merged = { a: 123, ...(pick() ? a : {}) };
  const n: number = merged.a;
}
