// expect-error: An expression of type 'void' cannot be tested for truthiness.
function assertIsString(x: unknown): asserts x is string {
  if (typeof x !== "string") throw new Error("not a string");
}

function main(): void {
  const v: unknown = "hi";
  if (assertIsString(v)) {
    console.log("never");
  }
}
