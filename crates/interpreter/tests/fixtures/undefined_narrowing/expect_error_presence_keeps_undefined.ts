// expect-error: Type 'number | undefined' is not assignable to type 'number'.
function read(value: { count?: number }): number {
  if ("count" in value) { return value.count; }
  return 0;
}
function main(): void { read({}); }
