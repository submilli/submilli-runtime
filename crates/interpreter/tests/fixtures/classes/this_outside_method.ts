// expect-error-count: 1
// expect-error: 'this' implicitly has type 'any' because it does not have a type annotation.
// expect-help: `this` is only valid inside a class method or constructor body
function describe(): string {
  return this.name;
}

function main(): void {}
