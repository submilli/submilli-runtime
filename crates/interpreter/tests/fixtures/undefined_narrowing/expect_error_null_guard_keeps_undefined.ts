// expect-error: Type 'string | undefined' is not assignable to type 'string'.
function read(value: string | null | undefined): string {
  if (value !== null) { return value; }
  return "null";
}
function main(): void { read(undefined); }
