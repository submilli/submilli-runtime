// expect-error: Type '[number, number, number]' is not assignable to type '[number, number]'.
// expect-help: Source has 3 element(s) but target allows only 2.
function main(): void {
  const pair: [number, number] = [1, 2];
  const wrong: [number, number] = [...pair, 3];
}
