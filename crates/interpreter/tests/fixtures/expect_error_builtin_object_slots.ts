// expect-error: Type 'string' is not assignable to type '{ length: string }'.
// expect-error: Type 'number[]' is not assignable to type '{ missing: number }'.
// expect-error: Cannot assign to 'size' because it is a read-only property.
// expect-help: cannot assign to readonly property `size`
function main(): void {
  const wrong: { length: string } = "abc";
  const missing: { missing: number } = [1, 2];
  const map: Readonly<Map<string, string>> = new Map<string, string>();
  map.size = 3;
}
