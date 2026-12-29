// expect-error: Type 'string' does not satisfy the constraint 'number'.
function main(): void {
  const x: FlatArray<number[][], string> = 1;
}
