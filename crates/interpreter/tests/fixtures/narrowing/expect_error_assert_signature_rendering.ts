// expect-help: asserts x is string
// expect-error: Expected 1 arguments, but got 0.
function assertIsString(x: unknown): asserts x is string {
  if (typeof x !== "string") throw new Error("not a string");
}

function main(): void {
  assertIsString();
}
