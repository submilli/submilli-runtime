// `Array.isArray` alone narrows a union of a readonly array and a string to
// the array.
function lengthOf(value: readonly number[] | string): number {
  if (Array.isArray(value)) {
    const list: readonly number[] = value;
    return list.length;
  }
  return -1;
}

function main(): void {
  assert(lengthOf([1, 2]) === 2 && lengthOf("text") === -1);
}
