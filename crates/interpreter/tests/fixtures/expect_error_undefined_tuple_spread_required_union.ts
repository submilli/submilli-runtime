// expect-error: Type '[number, (string | undefined)?]' is not assignable to type '[number, string | undefined] | [boolean]'.
function copy(value: [number, string?]): [number, string | undefined] | [boolean] {
  return [...value];
}
function main(): void {}
