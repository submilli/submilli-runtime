// expect-error-count: 1
// expect-error: Argument of type 'string | null' is not assignable to parameter of type 'string'.
// A call in the condition invalidates the preceding module-variable guard.
let needle: string | null = "x";
function clear(): boolean { needle = null; return false; }
function check(): boolean {
 if (needle !== null && !clear()) return "null".includes(needle);
 return false;
}
function main(): void { assert(check()); }
