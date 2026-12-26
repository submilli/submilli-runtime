interface Valued { valueOf(): number | bigint | string; }
type Tree = number | Tree[];
interface Loose { valueOf: () => unknown; }
enum Level { Low = 1, High }
enum Letter { A = "a", B = "b" }

class Money {
  constructor(private readonly cents: number) {}
  valueOf(): number { return this.cents; }
  toString(): string { return "money"; }
}
class Price extends Money {}
class Named {
  constructor(private readonly name: string) {}
  toString(): string { return this.name; }
}

// Marks the operands the test compares unconverted.
function operand<T>(value: T): T { return value; }

let trace = "";
function noted(label: string, value: number): Valued {
  trace = trace.concat(label);
  return {
    valueOf: (): number => {
      trace = trace.concat(label.toUpperCase());
      return value;
    },
  };
}
// The answers of `<`, `>`, `<=` and `>=`, in that order.
function generic<T>(a: T, b: T): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function numeric(a: number | bigint, b: number | bigint): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function text(a: string | number, b: string): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function textRight(a: string, b: string | number): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function bounded<T extends number>(a: T, b: T): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function member<R, K extends keyof R>(a: R, b: R, key: K): string {
  return bits(operand(a[key]) < operand(b[key]), operand(a[key]) > operand(b[key]), operand(a[key]) <= operand(b[key]), operand(a[key]) >= operand(b[key]));
}
function literals(a: "a" | 1, b: "b" | 2): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function templates(a: `v${number}`, b: `v${number}`): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function enums(a: Level, b: Level, c: Letter, d: Letter): string {
  return bits(operand(a) < operand(b), operand(a) >= operand(b), operand(c) < operand(d), operand(c) >= operand(d));
}
function objects(a: object, b: {}): string {
  return bits(operand(a) < operand(b), operand(a) > operand(b), operand(a) <= operand(b), operand(a) >= operand(b));
}
function bits(...answers: boolean[]): string {
  return answers.map((answer: boolean): string => answer ? "1" : "0").join("");
}
function thrown(run: () => boolean): string {
  try {
    return String(run());
  } catch (e) {
    return e instanceof TypeError ? "TypeError" : String(e);
  }
}

function main(): string {
  const one = 1;
  const big = 2n;
  const huge = 9007199254740993n;
  const yes: boolean = true;
  const no: boolean = false;
  const tree: Tree = [1];
  const otherTree: Tree = [2];
  const pair: [string, number] = ["a", 1];
  const otherPair: [string, number] = ["a", 2];
  const missing: unknown = undefined;
  const none: unknown = null;
  const zero: unknown = 0;
  const noPrimitive: Record<string, () => unknown> = {};
  for (const name of ["valueOf", "toString"]) noPrimitive[name] = (): unknown => ({});
  const fails: Loose = { valueOf: (): unknown => { throw new RangeError("own"); } };
  const hour = Temporal.Duration.from({ hours: 1 });
  const low: Level = Level.Low;
  const bigs: bigint[] = [1n, 2n];

  const ordered = operand(noted("a", 1)) < operand(noted("b", 2));
  const reversed = operand(noted("c", 1)) > operand(noted("d", 2));

  return [
    // A number and a bigint compare by value.
    bits(operand(one) < operand(big), operand(big) > operand(one), operand(one) >= operand(big), operand(big) <= operand(one)),
    numeric(2, 2n), numeric(2n, 2.5), numeric(-2n, -2.5), numeric(2.5, 2n), numeric(1n, NaN), numeric(NaN, 1n),
    numeric(1n, Infinity), numeric(-Infinity, 1n), numeric(huge, 9007199254740992), numeric(1n, 2n), numeric(2, 1),
    bits(operand(low) < operand(big), operand(bigs[0]) >= operand(one)),
    // Two strings compare as strings, and a string with a number as numbers.
    text("10", "9"), text(10, "9"), text(1, "x"), text(0, " "), textRight("10", "9"), textRight("10", 9), textRight("0x10", 16),
    generic("￿", "\u{10000}"),
    // Other values convert first.
    bits(operand(no) < operand(yes), operand(yes) > operand(no), operand(yes) <= operand(no), operand(yes) >= operand(yes)),
    bits(operand([1]) < operand([2]), operand([10]) < operand([9]), operand([1, 2]) >= operand([1])),
    generic(tree, otherTree), generic(pair, otherPair),
    generic({ k: 1 }, { k: 2 }),
    generic(new Money(1000), new Money(900)), generic(new Money(1), new Price(2)),
    generic(new Named("a"), new Named("b")),
    generic<Valued>({ valueOf: (): bigint => 3n }, { valueOf: (): string => "4" }),
    generic<Valued>({ valueOf: (): string => "x" }, { valueOf: (): bigint => 3n }),
    generic<Valued>({ valueOf: (): string => "10" }, { valueOf: (): string => "9" }),
    bounded(1, 2), member({ k: 2 }, { k: 1 }, "k"), member({ k: "a" }, { k: "b" }, "k"),
    literals("a", "b"), literals(1, "b"), literals(1, 2),
    templates("v10", "v9"), enums(Level.Low, Level.High, Letter.A, Letter.B), objects([1], [2]),
    generic(1, 2), generic(1n, 2n), generic("a", "b"), generic(false, true),
    generic<unknown>(missing, zero), generic<unknown>(none, zero), generic<unknown>(missing, missing),
    generic<unknown>(5n, "4"), generic<unknown>([3], 2n), generic<unknown>("0x10", 16n), generic<unknown>(1n, "1.5"),
    generic(new Map([[1, 2]]), new Map([[3, 4]])), generic(/a/, /b/), generic(new Uint8Array([1]), new Uint8Array([2])),
    thrown((): boolean => operand(noPrimitive) < operand(noPrimitive)),
    thrown((): boolean => operand(noPrimitive) < operand(fails)),
    thrown((): boolean => operand(fails) >= operand(noPrimitive)),
    thrown((): boolean => operand(hour) < operand(hour)),
    ordered ? "yes" : "no", reversed ? "yes" : "no", trace,
    operand(big) > operand(one) ? "greater" : "not greater",
  ].join("|");
}
