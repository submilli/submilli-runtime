// An assertion passed as a callback is not a type guard, so `filter`, `find`
// and `every` keep the element type, as tsc does.
// expect-error-count: 3
// expect-error: Type '(number | string)[]' is not assignable to type 'string[]'.
// expect-error: Type 'number | string | undefined' is not assignable to type 'string | undefined'.
function assertIsString(x: unknown): asserts x is string {
  if (typeof x !== "string") throw new Error("not a string");
}

function main(): void {
  const xs: (string | number)[] = ["a"];
  const strings: string[] = xs.filter(assertIsString);
  const found: string | undefined = xs.find(assertIsString);
  if (xs.every(assertIsString)) {
    const all: string[] = xs;
  }
}
