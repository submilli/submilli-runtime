// A spread tuple with an optional element passes as many arguments as it holds,
// so the arguments after it take their positions at run time.
function optionalMiddle(a: number, b?: string, ...rest: string[]): string {
  return `${a}|${b}|${rest.join(",")}`;
}

function genericOptionalMiddle<T>(a: T, b?: string, ...rest: string[]): string {
  return `${a}|${b}|${rest.join(",")}`;
}

function main(): void {
  const short: [number, string?] = [1];
  const long: [number, string?] = [1, "b"];
  assert(optionalMiddle(...short, "x") === "1|x|", "omitted tuple element shifts following argument");
  assert(optionalMiddle(...long, "x") === "1|b|x", "present tuple element retains position");
  assert(genericOptionalMiddle(...short, "x") === "1|x|", "generic optional tuple shifts arguments");
  const jsonOptional: [{ value: number }, undefined?] = [{ value: 1 }];
  assert(JSON.stringify(...jsonOptional, 2) === '{"value":1}', "JSON.stringify respects runtime argument positions");
}
