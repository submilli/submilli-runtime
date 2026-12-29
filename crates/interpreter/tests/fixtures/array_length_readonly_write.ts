// SUB-1762: as in tsc, a readonly array's length and a tuple's length can't
// be written.
// expect-error: Cannot assign to 'length' because it is a read-only property.
// expect-help: cannot assign to readonly property `length` on `readonly number[]`
// expect-help: cannot assign to readonly property `length` on `[number, number]`
function main(): void {
  const ro: readonly number[] = [1, 2];
  ro.length = 0;
  const pair: [number, number] = [1, 2];
  pair.length = 0;
}
