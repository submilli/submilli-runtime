// expect-error: Type '{ g: string; other: number }' is not assignable to type '{ g: number }'.
function main(): void {
  const result: { g: number } = Object.assign({ g: "wrong" }, { other: 1 });
}
