// expect-error: Type 'number | undefined' is not assignable to type 'number'.
// expect-error-count: 1
function main(): number {
  const counts = new Map<string, number>();
  let plays: number;
  try {
    plays = counts.get("a");
  } catch {
    return 0;
  }
  return plays;
}
