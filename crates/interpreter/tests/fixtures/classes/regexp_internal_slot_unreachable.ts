// A RegExp's state is an internal slot, which no property key reaches: `in`,
// `Object.hasOwn`, `Object.assign` and enumeration see an ordinary absent
// key, on a subclass instance too.
function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

class Tagged extends RegExp {
  label: string = "t";
}

function main(): void {
  const re = /a/g;
  const held: unknown = re;
  if (isRecord(held)) {
    assert(!("[[RegExpMatcher]]" in held), "`in` sees no internal slot");
    assert(!Object.hasOwn(held, "[[RegExpMatcher]]"), "`Object.hasOwn` sees no internal slot");
    assert(Object.keys(held).length === 0, "a RegExp lists no key");
  }
  const source: { [key: string]: number } = {};
  source["[[RegExpMatcher]]"] = 5;
  Object.assign(re, source);
  assert(re.test("a") && re.source === "a", "`Object.assign` adds a property, the state is kept");

  const tagged = new Tagged("b");
  const heldTagged: unknown = tagged;
  if (isRecord(heldTagged)) {
    assert(!("[[RegExpMatcher]]" in heldTagged), "a subclass instance hides the slot");
    assert(Object.keys(heldTagged).join() === "label", "and lists only its own fields");
    let forIn = "";
    for (const key in heldTagged) forIn = forIn + key;
    assert(forIn === "label", "for-in too");
  }
}
