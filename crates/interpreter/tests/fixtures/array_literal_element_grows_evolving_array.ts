// An element of a mixed array literal that grows an evolving array: it is
// inferred again alone, and sees the array's type from before the growth.
function main(): void {
  let grown = [];
  grown.push("s");
  const grownRows = [[true], [grown, grown.push(1)]];
  const grownRowsTyped: (boolean[] | (number | string[])[])[] = grownRows;
  assert(JSON.stringify(grownRowsTyped) === '[[true],[["s",1],2]]', "an element that grows an array");
  let grownOptionally = [];
  grownOptionally.push("s");
  const optionalRows = [[true], [grownOptionally, grownOptionally.push?.(1)]];
  const optionalRowsTyped: (boolean[] | (number | string[])[])[] = optionalRows;
  assert(JSON.stringify(optionalRowsTyped) === '[[true],[["s",1],2]]', "an optional call that grows an array");
  let grownChained = [];
  grownChained.push("s");
  const chainedRows = [[true], [grownChained, grownChained?.push(1)]];
  const chainedRowsTyped: (boolean[] | (number | string[])[])[] = chainedRows;
  assert(JSON.stringify(chainedRowsTyped) === '[[true],[["s",1],2]]', "an optional chain that grows an array");
}
