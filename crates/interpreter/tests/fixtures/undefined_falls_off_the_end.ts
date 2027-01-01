// A function that returns a value on one path and falls off its end on another
// yields `undefined` there. An unannotated closure's return type is then
// `T | undefined`, as TypeScript infers, and a context that expects `void`
// discards the value.
function maybe(flag: boolean): number | undefined { if (flag) { return 3; } }

function main(): void {
  assert(maybe(false) === undefined, "partial return falls through to undefined");
  assert(maybe(true) === 3, "explicit return retained");

  const fallsOff = (x: number) => { if (x > 0) { return x; } };
  assert(fallsOff(2) === 2 && fallsOff(-1) === undefined, "falling off the end");
  const typed: number | undefined = fallsOff(3);
  assert(typed === 3, "the inferred type is number | undefined");
  const mapped = [1, -1].map((x) => { if (x > 0) { return x; } });
  assert(mapped[0] === 1 && mapped[1] === undefined, "a callback that sometimes returns");

  let total = 0;
  [1, 2, 3].forEach((x) => {
    if (x > 2) {
      return x;
    }
    total = total + x;
  });
  assert(total === 3, "a value on one path, the end on another");
}
