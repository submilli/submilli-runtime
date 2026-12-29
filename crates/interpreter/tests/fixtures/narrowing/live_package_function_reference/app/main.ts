// expect-error: Argument of type 'number | null' is not assignable to parameter of type 'number'.
// A call in the condition invalidates the preceding module-variable guard.
import { relay } from "@test/live";
let current: number | null = 3;
function clear(): boolean { current = null; return false; }
function main(): void {
 if (current === null || clear()) return;
 const value = current;
 const forward = relay;
 const actual: unknown = forward(value);
 assert(actual === null);
}
