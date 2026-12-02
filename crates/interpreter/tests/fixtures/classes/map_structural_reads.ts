// A Map or Set reached through a structural type reads its members by name:
// the `size` getter and the methods, as a class instance's are read.
interface HasSize {
  readonly size: number;
}

function size(x: HasSize): number {
  return x.size;
}

function first(x: { get(key: string): number | undefined }): number | undefined {
  return x.get("a");
}

function main(): void {
  const map = new Map<string, number>([["a", 1]]);
  assert(size(map) === 1, "a Map at a structural interface");
  assert(size(new Set<number>([1, 2])) === 2, "a Set at a structural interface");
  assert(first(map) === 1, "a method through an object type");
  const held: unknown = map;
  assert((held as { size: number }).size === 1, "a checked cast to an object type");
  assert(Object.keys(map).length === 0, "the internal slot is no key");
}
