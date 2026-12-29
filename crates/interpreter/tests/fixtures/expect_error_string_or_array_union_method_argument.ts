// An argument must fit the method's signature on every member, as in tsc:
// `includes` on `string | number[]` takes neither a number nor a string. A
// wrong argument count is reported once, not once per member.
// expect-error: Argument of type '1' is not assignable to parameter of type 'string'.
// expect-error: Argument of type '"1"' is not assignable to parameter of type 'number'.
// expect-error: Expected 0-2 arguments, but got 3.
// expect-error-count: 3
function main(): void {
  const u: string | number[] = [1].length > 0 ? [1] : "1";
  const a = u.includes(1);
  const b = u.includes("1");
  const c = u.slice(1, 2, 3);
}
