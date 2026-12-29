// expect-error: Property 'count' is private and only accessible within class 'Counter'.
import { Counter } from "@test/counters";

function main(): void {
  Counter.count = 5;
  Counter.count += 1;
  Counter.count++;
}
