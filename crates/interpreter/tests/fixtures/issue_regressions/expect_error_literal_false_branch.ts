// expect-error: Type 'unknown' is not assignable to type 'string'.
function partial(x: unknown): string {
  if (x !== "a") { return x; }
  return "";
}
function main(): void {}
