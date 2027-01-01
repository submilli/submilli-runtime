// A Map's or Set's state is an internal slot, which no property key reaches:
// `in`, `Object.hasOwn`, `Object.assign` and a typed read see an ordinary
// absent key, on a subclass instance too. A property written onto a Map is an
// ordinary property, as in JavaScript, and so is a key of that spelling on any
// other object.
function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

class Tagged extends Map<string, number> {
  label: string = "t";
}

class Bracketed {
  private "[[q]]": number = 2;
  p: number = 1;
}

type Spelled = { size: number; "[[MapData]]"?: number };
type Extra = { size: number; extra?: number };

function main(): void {
  const map = new Map<string, number>([["a", 1]]);
  const held: unknown = map;
  if (isRecord(held)) {
    assert(!("[[MapData]]" in held), "`in` sees no internal slot");
    assert(!Object.hasOwn(held, "[[MapData]]"), "`Object.hasOwn` sees no internal slot");
  }
  const source: { [key: string]: number } = {};
  source["[[MapData]]"] = 5;
  Object.assign(map, source);
  assert(map.get("a") === 1, "`Object.assign` adds a property, the state is kept");

  const set = new Set<number>([1]);
  const other: { [key: string]: number } = {};
  other["[[SetData]]"] = 5;
  Object.assign(set, other);
  assert(set.has(1), "a Set's state is kept too");

  const tagged = new Tagged([["x", 1]]);
  const heldTagged: unknown = tagged;
  if (isRecord(heldTagged)) {
    assert(!("[[MapData]]" in heldTagged), "a subclass instance hides the slot");
    assert(Object.keys(heldTagged).join() === "label", "and lists only its own fields");
    let forIn = "";
    for (const key in heldTagged) forIn = forIn + key;
    assert(forIn === "label", "for-in too");
    assert(Object.keys({ ...heldTagged }).join() === "label", "and a spread");
  }

  // Instances the host builds carry the slot too.
  const grouped: unknown = Map.groupBy([1, 2, 3], (n: number) => n % 2);
  const joined: unknown = new Set<number>([1]).union(new Set<number>([2]));
  for (const built of [grouped, joined]) {
    if (isRecord(built)) {
      assert(Object.keys(built).length === 0, "a host-built instance lists no key");
      assert(!("[[MapData]]" in built) && !("[[SetData]]" in built), "nor its slot");
    }
  }

  const heldSpelled: unknown = new Map<string, number>([["a", 1]]);
  const spelled = heldSpelled as Spelled;
  assert(spelled["[[MapData]]"] === undefined, "a typed read finds no internal slot");

  const heldExtended: unknown = new Map<string, number>([["a", 1]]);
  const extended = heldExtended as Extra;
  extended.extra = 5;
  assert(extended.extra === 5 && extended.size === 1, "a property written onto a Map is kept");
  spelled["[[MapData]]"] = 7;
  assert(spelled["[[MapData]]"] === 7 && spelled.size === 1, "a key of that spelling too");

  assert(source["[[MapData]]"] === 5, "an ordinary object's key of that spelling is a key");
  const bracketed: unknown = new Bracketed();
  if (isRecord(bracketed)) {
    assert("[[q]]" in bracketed, "a script class's field of such a name is a field");
    assert(Object.hasOwn(bracketed, "[[q]]"), "and an own property");
  }
}
