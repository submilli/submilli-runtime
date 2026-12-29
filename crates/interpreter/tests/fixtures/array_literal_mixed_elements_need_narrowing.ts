// An element read from an array literal of mixed elements holds their union,
// so a use only one of them allows needs narrowing first, as in tsc.
// expect-error: Type 'number | string' is not assignable to type 'number'.
// expect-error: Property 'toUpperCase' does not exist on type 'number | string'.
// expect-error-count: 2
function main(): void {
  const row = [1, "x"];
  const id: number = row[0];
  const upper = row[1].toUpperCase();
  const cell = row[1];
  if (typeof cell === "string") console.log(cell.toUpperCase(), id, upper);
}
