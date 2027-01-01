// `instanceof Map` narrows an `unknown` to a `Map`, whose members are then read.
function main(): void {
  const held: unknown = new Map<string, number>([["a", 1]]);
  if (held instanceof Map) {
    assert(held.size === 1, "narrowing unknown reads the Map");
  } else {
    assert(false, "unknown holding a Map narrows to it");
  }
}
