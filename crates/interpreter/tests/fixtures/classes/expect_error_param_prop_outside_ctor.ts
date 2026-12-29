// expect-error: A parameter property is only allowed in a constructor implementation.
// expect-help: move the `public`/`private`/`readonly` modifier to a constructor parameter
function build(public x: number): number {
  return x;
}

function main(): void {
  assert(build(1) === 1);
}
