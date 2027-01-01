// A call on a `Map` or `Set` runs its method through the vtable, which an own
// property can't shadow, so a write naming one of its methods throws a
// `TypeError` (JavaScript would shadow the method). Any other property is
// written as JavaScript writes it.
type GetView = { get: (key: string) => number | undefined };
type ExtraView = { size: number; extra?: number };

class Tally extends Map<string, number> {}

function refused(write: () => void): boolean {
  try {
    write();
    return false;
  } catch (e) {
    return e instanceof TypeError && e.message.includes("Cannot assign to the method");
  }
}

function main(): void {
  const map = new Map<string, number>([["a", 1]]);
  const view: GetView = map;
  assert(refused(() => { view.get = (key: string) => 42; }), "a write through a view");
  const methods: { [key: string]: (key: string) => number } = {};
  methods["get"] = (key: string) => 42;
  assert(refused(() => { Object.assign(map, methods); }), "a write through `Object.assign`");
  assert(map.get("a") === 1 && view.get("a") === 1, "the method is untouched");
  const held: unknown = map;
  const extraView = held as ExtraView;
  extraView.extra = 5;
  assert(extraView.extra === 5, "another property is written");

  const tally: GetView = new Tally([["b", 2]]);
  assert(refused(() => { tally.get = (key: string) => 42; }), "a subclass instance too");

  const set = new Set<number>([1]);
  const hasView: { has: (value: number) => boolean } = set;
  assert(refused(() => { hasView.has = (value: number) => false; }), "a Set's method");
  assert(set.has(1), "and the Set is untouched");
}
