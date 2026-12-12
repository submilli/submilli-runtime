import { Counter, SubCounter, readSub } from "@test/counters";

class Local extends Counter {}
class GrandSub extends SubCounter {}

function main(): void {
  Counter.count = 5;
  assert(Counter.read() === 5);
  assert(Local.count === 5);
  assert(SubCounter.count === 5);
  assert(GrandSub.count === 5);

  Counter.count += 2;
  assert(Counter.read() === 7);
  assert(Local.count === 7);
  assert(SubCounter.count === 7);
  assert(GrandSub.count === 7);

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
