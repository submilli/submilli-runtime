import { Counter, SubCounter, readSub } from "@test/counters";

class Local extends Counter {}
class GrandSub extends SubCounter {}

// Reads a value as a plain `number`. In TypeScript, `assert(x === 1)` narrows `x`
// to `1`, so a later `assert(x === 2)` would not compile.
function current(value: number): number {
  return value;
}

function main(): void {
  Counter.count = 5;
  assert(Counter.read() === 5);
  assert(current(Local.count) === 5);
  assert(current(SubCounter.count) === 5);
  assert(current(GrandSub.count) === 5);

  Counter.count += 2;
  assert(Counter.read() === 7);
  assert(Local.count === 7);
  assert(SubCounter.count === 7);
  assert(current(GrandSub.count) === 7);

  // Through a local subclass name: creates Local's own property and leaves Counter's alone.
  Local.count = 9;
  assert(Local.count === 9);
  assert(Counter.count === 7);
  assert(Counter.read() === 7);

  // Through an imported subclass name: creates SubCounter's own property, observed by
  // both packages and inherited by GrandSub, while Counter and Local stay untouched.
  SubCounter.count = 42;
  assert(SubCounter.count === 42);
  assert(readSub() === 42);
  assert(GrandSub.count === 42);
  assert(Counter.count === 7);
  assert(Counter.read() === 7);
  assert(Local.count === 9);

  // Postfix on GrandSub creates GrandSub's own property, leaving SubCounter alone.
  const prev = GrandSub.count++;
  assert(prev === 42);
  assert(GrandSub.count === 43);
  assert(SubCounter.count === 42);
  assert(readSub() === 42);
  assert(Counter.count === 7);

  assert(Counter.LIMIT === 10);
  assert(Local.LIMIT === 10);
  assert(SubCounter.LIMIT === 10);
}
