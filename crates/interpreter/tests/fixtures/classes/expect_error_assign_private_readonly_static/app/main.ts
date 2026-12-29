// expect-error: Property 'SECRET' is private and only accessible within class 'Counter'.
// expect-error: Property 'hidden' is private and only accessible within class 'Counter'.
// expect-error: Cannot assign to 'SECRET' because it is a read-only property.
// expect-error: cannot assign to static method `Counter.hidden`
import { Counter } from "@test/counters";

function noop(): number {
  return 0;
}

function main(): void {
  Counter.SECRET = 7;
  Counter.hidden = noop;
}
