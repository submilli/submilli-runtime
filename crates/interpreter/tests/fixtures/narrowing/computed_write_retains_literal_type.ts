// expect-error: This comparison appears to be unintentional because the types '3' and '4' have no overlap.
// expect-error: missing `main` function
function check(index: number): void {
  const values: number[] = [3];
  if (values[0] === 3) {
    values[index] = 4;
    assert(values[0] === 4);
  }
}
