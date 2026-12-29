// expect-error: Type '[number, (string | undefined)?]' is not assignable to type '[number, string | undefined]'.
// expect-help: Source has 1 element(s) but target requires 2.
function copy(value: [number, string?]): [number, string | undefined] {
  return [...value];
}
function main(): void {}
