// An unannotated closure that returns a value on some paths and nothing on
// others returns `undefined` there, so its return type is `T | undefined`, as
// TypeScript infers. A bare `return;` and `return undefined;` mean the same. A
// `() => undefined` context accepts a body with no `return`, as TypeScript 5.1
// does.
function one(): number { return 1; }
class Holder { value: number | undefined; label?: string; }
function main(): void {
  const key: string = ["a"][0];
  const bare = () => { if (key === "a") { return; } return one(); };
  const explicit = function () { if (key === "b") { return 1; } return undefined; };
  const sometimes = (x: number) => { if (x > 0) { return x; } return undefined; };
  const nullable = () => { if (key === "a") { return; } return null; };
  const done: () => undefined = () => {};
  assert(bare() === undefined, "a bare return yields undefined");
  assert(explicit() === undefined, "an explicit undefined return");
  assert(sometimes(2) === 2 && sometimes(-1) === undefined, "a value on one path only");
  assert(nullable() === undefined, "null and undefined returns join");
  assert(done() === undefined, "a body with no return under an undefined context");
  const typed: number | undefined = sometimes(3);
  assert(typed === 3, "the inferred type is number | undefined");
  const mapped = [1, -1].map((x) => { if (x > 0) { return x; } return undefined; });
  assert(mapped[0] === 1 && mapped[1] === undefined, "a callback that sometimes returns");
  const h = new Holder();
  assert(h.value === undefined && h.label === undefined, "a field admitting undefined starts empty");
}
