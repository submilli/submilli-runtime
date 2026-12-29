// expect-error: Type 'number | undefined' is not assignable to type 'number'.
// expect-error: Variable 'plays' is used before being assigned.
// expect-error-count: 2
function choose(counts: Map<string, number>, assign: boolean): number {
  let plays: number;
  if (assign) {
    plays = counts.get("a");
  }
  return plays;
}

function main(): number {
  return choose(new Map(), false);
}
