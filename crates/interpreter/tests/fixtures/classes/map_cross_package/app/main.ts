import { Registry, counts, isMap } from "@test/coll";

class Local extends Registry {
  tag: string = "local";
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

function main(): void {
  const registry = new Registry();
  assert(registry.register("a") === 1 && registry.register("b") === 2, "an imported subclass");
  assert(registry instanceof Registry && registry instanceof Map, "is a Map here");
  assert(registry.size === 2, "an imported subclass reads the inherited getter");
  const local = new Local();
  local.register("c");
  for (const held of [registry as unknown, local as unknown]) {
    if (isRecord(held)) {
      assert(!("[[MapData]]" in held) && !Object.hasOwn(held, "[[MapData]]"), "no internal slot");
      assert(!Object.keys(held).includes("[[MapData]]"), "nor among the keys");
    }
  }
  assert(Object.keys(Object.assign({}, local)).join() === "tag", "assign copies own fields only");
  assert(local.get("c") === 1 && local.size === 1, "a subclass of an imported subclass");
  const built = counts(["x", "y", "x"]);
  assert(built instanceof Map && built.get("x") === 2, "a package's Map is a Map here");
  assert(isMap(new Map<string, number>()) && isMap(registry), "and this script's in the package");
  assert(!isMap(new Set<string>()), "a Set is not a Map");
}
