// expect-error-count: 6
// expect-error: Type 'true' is not assignable to type 'string | number | symbol'.
// expect-error: Type 'unknown' is not assignable to type 'string | number | symbol'.
// expect-error: Type 'null' is not assignable to type 'string | number | symbol'.
// expect-error: Type 'undefined' is not assignable to type 'string | number | symbol'.
// expect-error: Type '1n' is not assignable to type 'string | number | symbol'.
// expect-error: Type '{}' is not assignable to type 'string | number | symbol'.
function main(): void {
  const object = { a: 1 };
  const bool: boolean = true;
  const unknown: unknown = "a";
  bool in object;
  unknown in object;
  null in object;
  undefined in object;
  1n in object;
  ({}) in object;
}
