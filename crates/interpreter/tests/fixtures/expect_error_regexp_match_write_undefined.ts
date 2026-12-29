// An element of a match array is written as a `string`, as tsc types it.
// expect-error: Type 'undefined' is not assignable to type 'string'.
function main(): void {
  const m = "ab".match(/(a)/)!;
  m[1] = undefined;
}
