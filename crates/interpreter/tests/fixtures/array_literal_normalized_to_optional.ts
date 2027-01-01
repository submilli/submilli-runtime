// A normalized array of object literals fits a type whose field is optional:
// the field the normalization adds (`b?: undefined`, as in tsc) is
// absent, which any optional field allows.
type Row = { a: number; b?: number };

function total(rows: Row[]): number {
  let sum = 0;
  for (const r of rows) sum += r.a + (r.b ?? 0);
  return sum;
}

function main(): void {
  const rows = [{ a: 1 }, { a: 2, b: 10 }];
  const one: Readonly<Row> = rows[0];
  assert(total(rows) === 13 && one.a === 1, "passes as Row[] and Row");

  const asRows: readonly Readonly<Row>[] = rows;
  assert(asRows.length === 2 && asRows[1].b === 10, "and as an array of them");
}
