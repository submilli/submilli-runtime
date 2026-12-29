// An immediately invoked closure returns its value into the enclosing function.
// Its inferred union must fit that function's `void` return type, unlike a
// callback whose `void` context discards its result. tsc rejects both calls.
// expect-error: Type '5 | "s"' is not assignable to type 'void'.
// expect-error: Type 'number | undefined' is not assignable to type 'void'.
// expect-error-count: 2
function g(x: boolean): void {
  return (() => {
    if (x) {
      return 5;
    }
  })();
}

function h(x: boolean): void {
  return (() => {
    if (x) {
      return 5;
    }
    return "s";
  })();
}

function main(): void {
  g(true);
  h(true);
}
