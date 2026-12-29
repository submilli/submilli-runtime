// expect-error: Type 'string | null' is not assignable to type 'string'.
function read(value: string | null | undefined): string {
  if (value !== undefined) { return value; }
  return "missing";
}
function main(): void { read(null); }
