// A parameter's literal default may end before a hole of its pattern: the hole
// reads nothing, and a caller may pass the slots past it.
function skipped([a, , c = 5] = [1]): number {
  return a + c;
}

function main(): void {
  assert(skipped([1, 2, 3]) === 4, "a slot past a hole");
  assert(skipped() === 6, "a hole reads nothing");
}
