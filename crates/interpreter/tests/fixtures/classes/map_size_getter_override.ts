// A subclass's own `get size()` overrides the built-in getter wherever the
// instance is read: through the subclass, a `Map`, a union, a readonly view
// and a generic bound.
class Fixed extends Map<string, number> {
  get size(): number {
    return 42;
  }
}

class Deeper extends Fixed {}

class Keyed<K> extends Map<K, number> {
  get size(): number {
    return 7;
  }
}

class FewTags extends Set<string> {
  get size(): number {
    return 3;
  }
}

function boundSize<M extends Map<string, number>>(map: M): number {
  return map.size;
}

function sizeOf(map: Map<string, number>): number {
  return map.size;
}

function sizeOfEither(collection: Map<string, number> | Set<number>): number {
  return collection.size;
}

function sizeOfView(view: ReadonlyMap<string, number>): number {
  return view.size;
}

function main(): void {
  const fixed = new Fixed([["a", 1]]);
  assert(fixed.size === 42, "through the subclass");
  assert(sizeOf(fixed) === 42, "through a `Map`");
  assert(sizeOfEither(fixed) === 42, "through a union");
  assert(sizeOfView(fixed) === 42, "through a readonly view");
  assert(sizeOf(new Deeper()) === 42, "an inherited override");
  assert(new Keyed<string>().size === 7, "a generic subclass");
  assert(boundSize(fixed) === 42, "through a generic bound");
  const tags = new FewTags(["a"]);
  const either: Map<string, number> | Set<string> = tags;
  assert(tags.size === 3 && either.size === 3, "a `Set` subclass's override");
  assert(sizeOf(new Map<string, number>([["a", 1]])) === 1, "a plain `Map` keeps its own");
}
