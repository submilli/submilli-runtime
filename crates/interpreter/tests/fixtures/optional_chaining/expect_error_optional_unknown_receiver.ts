// expect-error: Property 'toUpperCase' does not exist on type '{}'.
// expect-help: cannot read `toUpperCase` on a value of type `unknown`
// expect-error: Property 'length' does not exist on type '{}'.
// expect-help: cannot read `length` on a value of type `unknown`
// expect-error: Element implicitly has an 'any' type because expression of type '0' can't be used to index type '{}'.
// expect-help: cannot index into a value of type `unknown`
// `?.` narrows away `null`, not `unknown`: every member of an un-narrowed
// `unknown` resolves to `unknown` again, which has no member to dispatch on and
// no Wasm lowering to reach.
function main(): void {
  const u: unknown = "hi";
  const called: unknown = u?.toUpperCase();
  const read: unknown = u?.length;
  const indexed: unknown = u?.[0];
  assert(called === read && read === indexed, "unreachable");
}
