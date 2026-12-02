// A class extends `Map` as JavaScript allows: implicit and explicit `super()`,
// inherited methods, an override that calls `super.set`, which the
// constructor's entries also go through, and the built-in's string form,
// JSON and equality. The Map's state is never an own property. tsc's library
// returns `this` from `set`, which has no spelling here, so the override
// returns the `Map`.
let calls = 0;

function callCount(): number {
  return calls;
}

class Tally extends Map<string, number> {
  set(key: string, value: number): Map<string, number> {
    calls = calls + 1;
    return super.set(key, value * 10);
  }

  describe(): string {
    return `${this.size} entries`;
  }
}

class Plain extends Map<string, number> {}

class Named extends Map<string, string> {
  label: string;

  constructor(label: string) {
    super();
    this.label = label;
  }
}

function main(): void {
  const tally = new Tally([["a", 1], ["b", 2]]);
  assert(callCount() === 2, "the constructor adds its entries through the override");
  assert(tally.get("a") === 10, "the override stored the entry");
  tally.set("c", 3);
  assert(callCount() === 3 && tally.get("c") === 30, "a call dispatches to the override");
  assert(tally.size === 3, "the inherited size getter");
  assert(tally instanceof Tally && tally instanceof Map, "a Tally is a Map");
  assert(String(tally) === "[object Map]", "the built-in string form");
  assert(tally.describe() === "3 entries", "an own method reads the inherited getter");
  // A Map's JSON is the object of its entries (JavaScript writes `{}`).
  assert(JSON.stringify(tally) === '{"a":10,"b":20,"c":30}', "a Map's JSON");

  const plain = new Plain();
  plain.set("x", 1);
  assert(plain.get("x") === 1 && plain.size === 1, "an implicit constructor");
  let seen = "";
  for (const [key, value] of plain) {
    seen = `${seen}${key}=${value}`;
  }
  assert(seen === "x=1", "iteration of a subclass");
  assert(JSON.stringify(Array.from(plain)) === '[["x",1]]', "Array.from of a subclass");
  const other = new Plain();
  other.set("x", 1);
  assert(plain !== other && plain === plain, "equality is identity, as a Map's is");

  const named = new Named("labels");
  named.set("k", "v");
  assert(named.label === "labels" && named.get("k") === "v", "an explicit super()");
  assert(JSON.stringify(Object.keys(named)) === '["label"]', "the Map's state is no key");
  assert(JSON.stringify(Object.entries(named)) === '[["label","labels"]]', "nor an entry");
}
