// A `readonly` rest parameter only permits reading.
// expect-error: Index signature in type 'readonly string[]' only permits reading.
// expect-help: cannot assign to an element of `readonly string[]`
// expect-error: Property 'push' does not exist on type 'readonly string[]'.
// expect-help: cannot call `push` on `readonly string[]`
// expect-error-count: 2
function f(...args: readonly string[]): void {
  args[0] = "abc";
  args.push("def");
}

function main(): void {}
