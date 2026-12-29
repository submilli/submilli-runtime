// expect-error: Type '{ [key: string]: number | string }' is not assignable to type '{ [key: string]: number }'.
// expect-help: expected
function build(key: string): Record<string, number> {
  const strings: Record<string, string> = { bad: "oops" };
  return { [key]: 1, ...strings };
}
function main(): void {
  const numbers = build("good");
  assert(numbers.bad === 0);
}
