interface Valued { valueOf(): number; }
type Tree = number | Tree[];
interface Loose { valueOf?: () => unknown; toString?: () => string; }

class Money {
  constructor(private readonly cents: number) {}
  valueOf(): number { return this.cents / 100; }
  toString(): string { return "money"; }
}
class Price extends Money {}
class Named {
  toString(): string { return "named"; }
}
class Plain {
  size: number = 1;
}
class Lazy {
  get valueOf(): () => number { return () => 7; }
}

class Span extends Temporal.Duration {}
class OwnSpan extends Temporal.Duration {
  valueOf(): never { throw new RangeError("own"); }
}

// Marks the operands the test adds unconverted.
function addend<T>(value: T): T { return value; }

let trace = "";
function note<T>(label: string, value: T): T {
  trace = trace.concat(label);
  return value;
}
function noted(label: string): Valued {
  return { valueOf: (): number => note(label, 1) };
}
function nothingReturned(): void {
  trace = trace.concat("v");
}
function append<T>(value: T): string { return "t" + addend(value); }
function prepend<T>(value: T): string { return addend(value) + "t"; }
function either(value: string | Money | number[] | null | undefined): string { return "e" + addend(value); }
function thrown(run: () => string): string {
  try {
    return run();
  } catch (e) {
    return e instanceof TypeError ? "TypeError" : String(e);
  }
}

function main(): string {
  const valued: Valued = { valueOf: (): number => 1 };
  const record = { k: 1 };
  const list = [1, 2];
  const nested = [[1], [2, 3]];
  const pair: [string, number] = ["p", 4];
  const tree: Tree[] = [1, [2, [3]]];
  const known: unknown = 3;
  const text: unknown = "\ud800";
  const nothing: unknown = undefined;
  const none: unknown = null;
  const big: unknown = 5n;
  const valueIsObject: Loose = { valueOf: (): unknown => ({}), toString: (): string => "text" };
  const bothObjects: Record<string, () => unknown> = {};
  for (const name of ["valueOf", "toString"]) bothObjects[name] = (): unknown => ({});
  const nullValued: Loose = { valueOf: (): unknown => null };
  const absent: Loose = { valueOf: undefined };
  const fails: Loose = { valueOf: (): unknown => { throw new TypeError("no value"); } };
  const duration = Temporal.Duration.from({ hours: 1 });

  let s = "a";
  s += addend(valued);
  s += addend(record);
  const holder = { text: "h" };
  holder.text += addend(valued);
  const texts = ["i"];
  texts[0] += addend(list);
  const order = note("1", "x") + addend(note("2", noted("3")));
  const reversed = addend(note("4", noted("6"))) + note("5", "x");
  const chain = "c" + addend(valued) + addend(list) + "!" + addend(known);

  return [
    s, holder.text, texts[0],
    "b" + addend(valued),
    addend(valued) + "b",
    "c" + addend(record),
    "d" + addend(list),
    "d" + addend(nested),
    "d" + addend(pair),
    "d" + addend(tree), "d" + addend(tree[1]),
    "e" + addend(known),
    ("e" + addend(text) === "e\ud800") + "",
    "e" + addend(nothing),
    "e" + addend(none),
    addend(big) + "e",
    "m" + addend(new Money(150)),
    "m" + addend(new Price(250)),
    "m" + addend(new Named()),
    "m" + addend(new Plain()),
    "m" + addend(new Lazy()),
    "m" + addend(new Map([[1, 2]])),
    "m" + addend(new Set([1])),
    "m" + addend(new Uint8Array([1, 2])),
    "m" + addend(/a/g),
    "m" + addend(new Error("bad")),
    append(valued), append(list), append(2), append("s"), append(true),
    prepend(valued), prepend(list), prepend(2), prepend(undefined),
    either("s"), either(new Money(100)), either([1, 2]), either(null), either(undefined),
    "o" + addend(valueIsObject),
    "o" + addend(nullValued),
    "o" + addend(absent),
    thrown(() => "o" + addend(bothObjects)),
    thrown(() => "o" + addend(fails)),
    thrown(() => "o" + addend(duration)),
    thrown(() => addend(duration) + "o"),
    thrown(() => "o" + addend(new Span(1))),
    thrown(() => "o" + addend(new OwnSpan(1))),
    "o" + `${duration}`,
    order, reversed, chain,
    "v" + addend(nothingReturned()),
    trace,
  ].join("|");
}
