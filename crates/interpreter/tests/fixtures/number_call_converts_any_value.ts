// SUB-2904: `Number(value)` takes any value and converts it as JavaScript does.
// An object is converted by its `valueOf`, then its `toString`.
class Money {
  cents: number;
  constructor(cents: number) {
    this.cents = cents;
  }
  valueOf(): number {
    return this.cents / 100;
  }
}
class Label {
  toString(): string {
    return " 42 ";
  }
}
class Refusing {
  valueOf(): number {
    throw new RangeError("no number");
  }
}
interface Convert {
  (value?: unknown): number;
}
function convert(value: unknown): number {
  return Number(value);
}
function main(): void {
  const row = JSON.parse('{"count":"12","none":null}') as Record<string, unknown>;
  assert(Number(row["count"]) === 12);
  assert(Number(row["none"]) === 0);
  assert(isNaN(Number(row["missing"])));

  assert(Number(null) === 0);
  assert(isNaN(Number({})) && isNaN(Number("x")));
  assert(Number([]) === 0 && Number([5]) === 5 && Number(["7"]) === 7 && isNaN(Number([1, 2])));
  assert(isNaN(Number(() => 1)) && isNaN(Number(new Map<string, number>())));

  assert(Number(new Money(250)) === 2.5);
  assert(Number(new Label()) === 42);
  assert(Number({ valueOf: () => 3 }) === 3);
  assert(Number({ valueOf: () => 7n }) === 7);
  assert(Number({ toString: () => "0x10" }) === 16);
  let refused = "";
  try {
    Number(new Refusing());
  } catch (e) {
    if (e instanceof RangeError) refused = e.message;
  }
  assert(refused === "no number");

  assert(Object.is(convert(-0), -0) && convert(true) === 1);
  assert(convert(10n ** 400n) === Infinity && convert(-(10n ** 400n)) === -Infinity);
  assert(isNaN(convert(undefined)) && convert(null) === 0 && isNaN(convert("\ud800")));

  const call: Convert = Number;
  assert(call() === 0 && isNaN(call(undefined)) && call(null) === 0 && call([5]) === 5);
}
