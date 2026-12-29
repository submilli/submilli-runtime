// expect-error: Type 'string | null' is not assignable to type 'string'.
function read(x: string | null): string {
  { const x: string | null = "inner"; if (x === null) { return "nil"; } }
  return x;
}
export function main(): void {}
