// A `const` bound to a `?:` of literals has exactly those literal types, so a
// narrower target rejects it, as in TypeScript.
// expect-error: Type '"a" | "b"' is not assignable to type '"a"'.
// expect-error: Type '1 | 2' is not assignable to type '1'.
// expect-error: Type '"x" | "y" | "z"' is not assignable to type '"x"'.
// expect-error-count: 3
function pick(): boolean {
  return "ab".length === 2;
}

function main(): void {
  const cond = pick();
  const letter = cond ? "a" : "b";
  const onlyA: "a" = letter;
  const digit = cond ? 1 : 2;
  const onlyOne: 1 = digit;
  const nested = cond ? (cond ? "x" : "y") : "z";
  const onlyX: "x" = nested;
}
