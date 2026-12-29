// A spread copies a class instance's own fields, never its getters, as in
// JavaScript. TypeScript's type still promises the getter's property, so
// reading it from the copy throws `MissingValueError` rather than giving
// `undefined` at the property's type.
class Getter {
  get hi(): number {
    return 5;
  }
}

class Method {
  hi(): number {
    return 1;
  }
}

class PrivateGetter {
  own: number = 1;
  private get hi(): number {
    return 5;
  }
}

class Backed extends Getter {
  own: number = 2;
}

interface HasHi {
  readonly hi: number;
}

function failure(read: () => unknown): string {
  try {
    read();
  } catch (e: MissingValueError) {
    return e.message;
  }
  return "";
}

function assertMissing(read: () => unknown, what: string): void {
  assertCopyLacks(read, "hi", what);
}

function assertCopyLacks(read: () => unknown, property: string, what: string = property): void {
  const message = failure(read);
  assert(message.startsWith(`property "${property}" is missing: this object is a spread's copy`), `${what}: ${message}`);
}

function readGeneric<T extends HasHi>(value: T): number {
  return value.hi;
}

function copyOf<T>(source: { readonly hi: T }): T {
  const copy = { ...source };
  return copy.hi;
}

function readOptional(value: { readonly hi?: number }): number | undefined {
  return value.hi;
}

function reads(): void {
  const getter: HasHi = new Getter();
  const copy = { ...getter };
  // The annotation keeps `assert` from narrowing `copy`, whose `hi` is read below.
  const present: boolean = "hi" in copy;
  assert(Object.keys(copy).length === 0 && !present && !Object.hasOwn(copy, "hi"));
  assert(JSON.stringify(copy) === "{}");

  assertMissing(() => copy.hi, "field");
  assertMissing(() => copy.hi + 1, "operand");
  assertMissing(() => typeof copy.hi, "typeof");
  assertMissing(() => copy["hi"], "element");
  assertMissing(() => {
    const { hi } = copy;
    return hi;
  }, "pattern");
  assertMissing(() => [copy].at(0)?.hi, "optional chain");
  assertMissing(() => readGeneric(copy), "type parameter's constraint");
  assertMissing(() => copyOf(getter), "type parameter");
  assertMissing(() => ({ ...copy }).hi, "copy of a copy");
  const structural: { readonly hi: number } = getter;
  const { ...rest } = structural;
  assertMissing(() => rest.hi, "rest");

  // These types have room for `undefined`.
  assert(readOptional(copy) === undefined);
  const wide: { readonly hi: unknown } = new Getter();
  assert({ ...wide }.hi === undefined);
}

function ownFieldsStay(): void {
  const backed: { own: number; readonly hi: number } = new Backed();
  const copy = { ...backed };
  assert(copy.own === 2 && Object.keys(copy).join() === "own");
  assertMissing(() => copy.hi, "inherited getter");

  const hidden: {} = new Getter();
  assert({ ...{ hi: 3 }, ...hidden }.hi === 3, "a getter doesn't replace an own field");
  const getter: HasHi = new Getter();
  const later = { ...getter, hi: 4 };
  assert(later.hi === 4 && Object.keys(later).join() === "hi");
}

function writes(): void {
  const getter: HasHi = new Getter();
  const copy: { hi: number } = { ...getter };
  assertMissing(() => copy.hi++, "increment");
  assertMissing(() => (copy.hi += 1), "compound assignment");
  copy.hi = 9;
  copy.hi++;
  assert(copy.hi === 10 && Object.keys(copy).join() === "hi");
  assert({ ...copy }.hi === 10);
}

// No operand's method fills the slot, on either side of the getter.
function methods(): void {
  const getter: HasHi = new Getter();
  const method: { hi(): number } = new Method();
  const hiddenMethod: {} = new Method();
  const hiddenGetter: {} = new Getter();
  assertMissing(() => ({ ...method, ...getter }).hi, "earlier method");
  assertMissing(() => ({ ...getter, ...method }).hi, "later method");
  assertMissing(() => ({ ...getter, ...hiddenMethod }).hi, "hidden later method");
  assertMissing(() => ({ ...getter, ...hiddenMethod, x: 1 }).hi, "before another field");
  assertMissing(() => ({ ...method, ...hiddenGetter }).hi, "hidden later getter");

  const copy = { ...getter };
  assertMissing(() => ({ ...copy, ...hiddenMethod }).hi, "method after a copy");
  const beforeCopy: { readonly hi: number } = { ...hiddenMethod, ...copy };
  assertMissing(() => beforeCopy.hi, "method before a copy");
  assertMissing(() => ({ ...{ ...copy }, ...hiddenMethod }).hi, "method after a copy of a copy");

  // A name that no type promises leaves the method callable.
  const hiddenPrivate: { own: number } = new PrivateGetter();
  assert({ ...hiddenPrivate, ...method }.hi() === 1);
  assert({ ...method, ...hiddenPrivate }.hi() === 1);
  const { hi, ...rest } = copyableGetter();
  assert(hi === 5 && { ...rest, ...method }.hi() === 1);
}

function copyableGetter(): { readonly hi: number; own: number } {
  return new Backed();
}

function computedKeys(): void {
  const getter: HasHi = new Getter();
  const key = "x" + "y";
  const copy: { readonly hi: number } = { [key]: 1, ...getter };
  assertMissing(() => copy.hi, "beside a computed key");
  assert(Object.keys(copy).join() === "xy");

  // A write adds the property after the others.
  const literal: { readonly hi: number } = { [key]: 1, ...getter, b: 2, hi: 3 };
  assert(literal.hi === 3 && Object.keys(literal).join() === "xy,b,hi");
  const computed: { readonly hi: number } = { ...getter, b: 2, ["h" + "i"]: 3 };
  assert(computed.hi === 3 && Object.keys(computed).join() === "b,hi");
  const field: { hi: number } = { ...getter, [key]: 1 };
  field.hi = 2;
  field.hi++;
  assert(field.hi === 3 && Object.keys(field).join() === "xy,hi");
  const fieldCopy = { ...field };
  assert(fieldCopy.hi === 3 && Object.keys(fieldCopy).join() === "xy,hi");
  const record: Record<string, number> = { ...getter, [key]: 0 };
  for (let i = 0; i < 40; i++) {
    record[`k${i}`] = i;
  }
  for (let i = 0; i < 3; i++) {
    record["hi"] = i;
    assert(record["hi"] === i && Object.keys(record).length === 42);
    assert(Object.keys(record).at(-1) === "hi");
  }

  const items: { readonly length: number } = [1, 2];
  const itemsCopy: { readonly length: number } = { [key]: 1, ...items };
  assertCopyLacks(() => itemsCopy.length, "length");
}

function main(): void {
  reads();
  ownFieldsStay();
  writes();
  methods();
  computedKeys();
}
