// `Map` and `Set` are classes, so `instanceof` tests them like any class:
// it narrows a union of the two, reads through `unknown`, and backs a guard.
function describe(x: Map<string, number> | Set<string>): string {
  return x instanceof Map ? `map:${x.get("a")}` : `set:${x.has("b")}`;
}

function isMap(value: unknown): value is Map<unknown, unknown> {
  return value instanceof Map;
}

function main(): void {
  const map = new Map<string, number>([["a", 1]]);
  const set = new Set<string>(["b"]);
  assert(map instanceof Map, "a Map is a Map");
  assert(set instanceof Set, "a Set is a Set");
  assert(describe(map) === "map:1", "narrows a Map | Set to the Map");
  assert(describe(set) === "set:true", "narrows a Map | Set to the Set");

  const values: unknown[] = [map, set, {}, [], "x", 1, null, undefined];
  let maps = 0;
  let sets = 0;
  for (const value of values) {
    if (value instanceof Map) maps = maps + 1;
    if (value instanceof Set) sets = sets + 1;
  }
  assert(maps === 1 && sets === 1, "nothing else is a Map or a Set");

  const held: unknown = map;
  if (held instanceof Map) {
    assert(held.size === 1, "narrowing unknown reads the Map");
  } else {
    assert(false, "unknown holding a Map narrows to it");
  }
  assert(isMap(map) && !isMap(set), "a guard written with instanceof");
}
