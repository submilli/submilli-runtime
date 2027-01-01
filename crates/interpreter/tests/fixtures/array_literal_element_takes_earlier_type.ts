// An element that needs a hint takes the earlier elements' type when it then
// fits: `new Set()` after a `Set<number>` is a `Set<number>`.
function main(): void {
  const seen = [{ name: "a", ids: new Set<number>() }, { name: "b", ids: new Set() }];
  seen[1].ids.add(3);
  const byKey = [[new Map<string, number>()], [new Map()]];
  byKey[1][0].set("k", 4);
  assert(seen[1].ids.size === 1 && byKey[1][0].get("k") === 4, "the earlier type when it fits");
  let nextId = 1;
  const buckets = [{ id: nextId++, seen: new Set<string>() }, { id: nextId++, seen: new Set() }];
  buckets[1].seen.add("x");
  assert(nextId === 3 && buckets[1].seen.size === 1, "a writing element that fits the earlier type");
}
