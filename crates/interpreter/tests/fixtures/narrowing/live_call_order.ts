// expect-error-count: 1
// expect-error: Cannot invoke an object which is possibly 'null'.
// expect-help: the called value has type `((arg0: number) => number) | null`
// A call in the condition invalidates the preceding module-variable guard.
let callback: ((value: number) => number) | null = (value: number): number => value;
let calls = 0;
function clear(): boolean { callback = null; return false; }
function argument(): number { calls += 1; return 1; }
function main(): void {
 let caught = false;
 try { if (callback !== null && !clear()) callback(argument()); }
 catch (error) { caught = error instanceof TypeError; }
 assert(caught); assert(calls === 1);
}
