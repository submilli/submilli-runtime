// A guard on `obj[key]` narrows later reads of `obj[key]` when `key` holds
// one value for its whole life: a `const`, or a parameter or `let` never
// assigned. This is how TypeScript narrows these reads.
type Thing = { a: string | null; b: number | null };

function upperOf(obj: Record<string, string>, key: string): string {
  if (obj[key] !== undefined) {
    return obj[key].toUpperCase();
  }
  const doubled = key + key;
  if (obj[doubled] === undefined) {
    return "-";
  }
  return obj[doubled];
}

function lengthOf(obj: Thing, key: "a" | "b"): number {
  if (obj[key] === null) {
    return -1;
  }
  if (typeof obj[key] === "string") {
    return obj[key].length;
  }
  return obj[key] + 100;
}

function throughLet(obj: Thing, position: "a" | "b"): number {
  let at = position;
  if (obj[at] !== null) {
    if (typeof obj[at] === "string") {
      return obj[at].length;
    }
    return obj[at] * 10;
  }
  return 0;
}

function keyInBlock(obj: Record<string, string>, flag: boolean): number {
  if (flag) {
    const key = "k";
    if (obj[key] === undefined) {
      return -1;
    }
    return obj[key].length;
  }
  return 0;
}

function main(): void {
  assert(upperOf({ x: "ab" }, "x") === "AB", "a parameter key");
  assert(upperOf({ xx: "both" }, "x") === "both" && upperOf({}, "x") === "-", "a `const` key");
  assert(lengthOf({ a: "abc", b: null }, "a") === 3 && lengthOf({ a: null, b: 5 }, "b") === 105, "nested guards");
  assert(lengthOf({ a: null, b: null }, "a") === -1, "an early exit");
  const both: Thing = { a: "abcd", b: 2 };
  assert(throughLet(both, "a") === 4 && throughLet(both, "b") === 20, "a `let` key never assigned");
  assert(throughLet({ a: null, b: 2 }, "a") === 0, "a null under a `let` key");
  assert(keyInBlock({ k: "kk" }, true) === 2 && keyInBlock({}, true) === -1, "a key declared in a block");
}
