// An evolving array keeps the type of what it holds when the expression that
// grows it, resets it or tests it holds it too.
function main(): void {
  const nested = [];
  nested.push(nested.push("s"));
  const nestedValues: (string | number)[] = nested;
  assert(nestedValues[0] === "s" && nestedValues[1] === 1, "argument growth is preserved");
  let replaced = [];
  replaced.push((replaced = ["s"]).length);
  const replacement: string[] = replaced;
  assert(replacement[0] === "s" && replacement.length === 1, "held receiver precedes arguments");
  let indexed = [];
  indexed.push(0);
  indexed[0] = (indexed = ["fresh"]).length;
  const indexedReplacement: string[] = indexed;
  assert(indexedReplacement[0] === "fresh", "index receiver precedes value");
  let resetInside = [];
  resetInside.push(1);
  resetInside.push((resetInside = []).length === 0 ? "x" : "x");
  const resetStrings: string[] = resetInside;
  assert(resetStrings.length === 0, "argument reset leaves a different receiver");
  const guarded = [];
  guarded.push(1);
  if (Array.isArray(guarded)) guarded.push("s");
  const guardedValues: (number | string)[] = guarded;
  assert(guardedValues.length === 2, "guards preserve evolution");
  const optional = [];
  optional?.push(1);
  optional.unshift?.(2);
  const optionalLength: string = optional?.push(3).toString();
  const optionalNumbers: number[] = optional;
  assert(optionalLength === "3" && optionalNumbers.join(",") === "2,1,3", "optional method growth");
  let uninitialized;
  assert(uninitialized === undefined, "initial undefined");
  uninitialized = [];
  uninitialized.push(2);
  const inferred: number[] = uninitialized;
  assert(inferred[0] === 2, "uninitialized becomes evolving array");
}
