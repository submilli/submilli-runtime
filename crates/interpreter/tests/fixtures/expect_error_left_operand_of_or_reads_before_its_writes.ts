// A context the left operand of `||` doesn't fit isn't retried when the
// operand writes: its first pass has already narrowed `s` to `"b"`, so a
// second would read `k` as `"b"` where it holds `"a"`. As in tsc, it is
// rejected.
// expect-error: Type '"a"' is not assignable to type '"b"'.
// expect-error: This kind of expression is always truthy.
// expect-error: Type '{ k: "a"; z: "b" } | { k: "b"; z: string }' is not assignable to type '{ k: "b"; z: string }'.
function only(k: "b"): string {
  switch (k) {
    case "b":
      return "B";
  }
}

function main(): void {
  let s: "a" | "b" = "a";
  const r: { k: "b"; z: string } = { k: s, z: (s = "b") } || { k: "b", z: "" };
  console.log(only(r.k));
}
