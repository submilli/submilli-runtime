// expect-error: Type 'number | null' is not assignable to type 'number'.
// A call in the condition invalidates the preceding module-variable guard.
import { field } from "@test/live";
let current: number | null = 3;
function clear(): boolean { current = null; return false; }
function main(): void {
 if (current === null || clear()) return;
 const value = current;
 const actual: unknown = field({ n: value });
 assert(actual === null);
}
