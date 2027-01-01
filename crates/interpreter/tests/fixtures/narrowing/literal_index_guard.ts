function writesInvalidate(): void {
  let values: unknown[] = ["a"];
  if (values[0] === "a") {
    values[0] = 3;
    assert(values[0] === 3);
  }
  values = ["a"];
  if (values[0] === "a") {
    values = [false];
    assert(values[0] === false);
  }
}
function numericWritesInvalidate(): void {
  const values: number[] = [1];
  if (values[0] === 1) {
    values[0]++;
    assert(values[0] === 2);
  }
  if (values[0] === 2) {
    values[0] += 1;
    assert(values[0] === 3);
  }
}
function main(): void {
  writesInvalidate();
  numericWritesInvalidate();
}
