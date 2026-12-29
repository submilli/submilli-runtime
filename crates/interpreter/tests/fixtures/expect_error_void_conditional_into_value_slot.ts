// expect-error: Type 'void' is not assignable to type 'number'.
// expect-error: Argument of type 'number | void' is not assignable to parameter of type 'number'.
function f(): void {}

function n(): number {
  return 1;
}

function take(x: number): void {}

function main(): void {
  const k: string = ["a"][0];
  const bound = k === "a" ? f() : n();
  assert(bound === undefined, "conditional void branch is a value");
  take(k === "a" ? n() : f());
}
