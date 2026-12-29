// expect-error: Type 'unknown' is not assignable to type 'string'.
function partial(x: unknown, allow: boolean): string {
  if (typeof x === "string" || allow) { return x; }
  return "";
}
function main(): void {}
