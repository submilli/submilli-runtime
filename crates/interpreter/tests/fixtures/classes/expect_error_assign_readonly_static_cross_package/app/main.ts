// expect-error: Cannot assign to 'LIMIT' because it is a read-only property.
// expect-help: cannot assign to static readonly field `Counter.LIMIT`
import { Counter } from "@test/counters";

function main(): void {
  Counter.LIMIT = 20;
}
