// expect-error: Type 'string' is not assignable to type 'number'.
function main(): void {
  const pair: [number, string] = [1, "two"];
  const wrong: [number, number] = [...pair];
}
