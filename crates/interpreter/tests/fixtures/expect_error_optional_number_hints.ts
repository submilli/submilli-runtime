// expect-help: `Map.get` returns undefined for a missing key
// expect-help: ?? 0
// expect-help: check it first
// expect-error: Object is possibly 'undefined'.
// expect-error: 'count' is possibly 'undefined'.
function main(): void {
  const scores = new Map<string, number>();
  const next = scores.get("missing") + 1;
  let count: number | undefined = undefined;
  count++;
}
