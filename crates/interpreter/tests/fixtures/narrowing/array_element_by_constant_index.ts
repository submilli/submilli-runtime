// A guard on `items[at]` narrows later reads of `items[at]` when `at` holds
// one value for its whole life, as a `let` never assigned does.
function element(items: (string | number | null)[], position: number): number {
  let at = position;
  if (items[at] !== null) {
    if (typeof items[at] === "string") {
      return items[at].length;
    }
    return items[at] * 10;
  }
  return 0;
}

function main(): void {
  assert(element(["abcd", 2], 0) === 4 && element(["x", 2], 1) === 20 && element([null], 0) === 0, "an element");
}
