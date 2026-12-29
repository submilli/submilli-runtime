// The point of the `string | undefined` return: an out-of-range read can no longer
// be used as a string without narrowing it first.
// expect-error: Type 'string | undefined' is not assignable to type 'string'.
function main(): void {
  const s = "abc";
  const c: string = s.at(0);
}
