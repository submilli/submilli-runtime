// A spread array literal takes its elements' context from the array it is
// spread into, also through parentheses.
function main(): void {
  const direct: ((n: number) => number)[] = [...[(n) => n + 1]];
  const parenthesized: ((n: number) => number)[] = [...(([(n) => n + 1]))];
  assert(direct[0](2) === 3, "direct array context");
  assert(parenthesized[0](2) === 3, "parenthesized array keeps the same context");
}
