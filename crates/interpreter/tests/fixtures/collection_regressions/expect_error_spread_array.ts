// expect-error: tuple literal spread requires a fixed-length tuple, got `number[]`
// expect-error: Type '[]' is not assignable to type '[number, number]'.
function main(): void {
  const array = [1, 2];
  const pair: [number, number] = [...array];
}
