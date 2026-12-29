// An array literal of regular literal types has those literal types as its
// element type, as in TypeScript, so a different literal can't be added.
// expect-error: Argument of type '"other"' is not assignable to parameter of type '"hello"'.
// expect-error: Type '3' is not assignable to type '1 | 2'.
// expect-error-count: 2
function build(h: "hello", n: 1 | 2): void {
  const greetings = [h];
  greetings.push("other");
  let sizes = [n, n];
  sizes[0] = 3;
}

function main(): void {}
