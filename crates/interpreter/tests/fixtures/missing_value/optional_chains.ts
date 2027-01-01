// SUB-2148: `?.` checks a base that may be missing, but the chain keeps the
// type tsc gives it. So the chain is itself a missing value: a check around
// it sees `undefined`, a local it initializes holds it maybe missing, and any
// other read throws.
type Side = "left" | "right";

function message(read: () => string): string {
  try {
    return "=" + read();
  } catch (e: MissingValueError) {
    return e.message;
  }
}

interface Repo {
  items(): { name: string }[];
}

function main(): void {
  const arr: { tag: Side }[] = [{ tag: "left" }, { tag: "left" }];

  // An index of its own for each check: in TypeScript, `assert` narrows the one it checks.
  assert(arr[5]?.tag === undefined, "`=== undefined` around the chain");
  assert(!(arr[6]?.tag === "left"), "`===` with a value around the chain");
  assert((arr[7]?.tag ?? "none").startsWith("none"), "`??` around the chain");
  let i = 0;
  while (arr[i]?.tag === "left") i += 1;
  assert(i === 2, "a loop that walks off the end stops");

  const tag: Side = arr[1]?.tag;
  assert(tag === "left", "the chain has tsc's type");
  // A message may name the whole chain or only the read that found no value.
  const held = message(() => { const t = arr[5]?.tag; return t; });
  assert(
    held.startsWith("`t` is missing: `arr[5]") && held.endsWith("` on line 33 found no value"),
    "a local holds the chain maybe missing",
  );
  assert(message(() => { const t = arr[5]?.tag; return t ?? "none"; }) === "=none", "a check on that local");
  const placed = message(() => { const t: Side = arr[5]?.tag; return t; });
  assert(
    placed.startsWith("index 5 is out of range for `arr`") || placed.startsWith("`arr[5]` on line "),
    "a place of type `Side` reads the base",
  );

  // A method call in the chain folds with its callee; the steps after it
  // still reach the check.
  const repos: Repo[] = [{ items: () => [] }];
  assert((repos[0]?.items()[3] ?? { name: "d" }).name === "d", "a missing last step after a method call");
  assert((repos[0]?.items()[3]?.name ?? "d") === "d", "a missing step after a method call");
}
