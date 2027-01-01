// Testing an unannotated `const` tests its initializer: a stored condition
// narrows the element of a `readonly` tuple it was read from.
function readonlyTuple(pair: readonly [string | number]): number {
  const isString = typeof pair[0] === "string";
  if (isString) {
    return pair[0].length;
  }
  return 0;
}

function main(): void {
  assert(readonlyTuple(["abc"]) === 3 && readonlyTuple([1]) === 0, "a readonly tuple element");
}
