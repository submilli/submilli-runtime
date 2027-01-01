// A spread copies own enumerable fields only, as in JavaScript: neither a class
// instance's getter nor an array's `length`. Reading what the copy's type still
// promises throws `MissingValueError` rather than giving `undefined`.
class Getter {
  get hi(): number {
    return 5;
  }
}

function failure(read: () => unknown): string {
  try {
    read();
  } catch (e: MissingValueError) {
    return e.message;
  }
  return "";
}

function assertCopyLacks(read: () => unknown, property: string): void {
  const message = failure(read);
  assert(message.startsWith(`property "${property}" is missing: this object is a spread's copy`), `${property}: ${message}`);
}

function copyOf<T>(source: { readonly hi: T }): T {
  const copy = { ...source };
  return copy.hi;
}

function main(): void {
  const getter: { readonly hi: number } = new Getter();
  assertCopyLacks(() => copyOf(getter), "hi");

  const hidden: {} = new Getter();
  assert({ ...{ hi: 3 }, ...hidden }.hi === 3, "a getter doesn't replace an own field");

  const key = "x" + "y";
  const items: { readonly length: number } = [1, 2];
  const itemsCopy: { readonly length: number } = { [key]: 1, ...items };
  assertCopyLacks(() => itemsCopy.length, "length");
}
