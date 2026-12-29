// expect-error-count: 1
// expect-error: Operator '+' cannot be applied to types 'number | Value' and 'number'.
// expect-help: `+` not defined for `number | Value` and `number`
// A call in the condition invalidates the preceding module-variable guard.
let calls: number = 0;
class Value {
  valueOf(): number { calls += 1; return 7; }
  toString(): string { calls += 10; return "wrong"; }
}
let value: number | Value = 3;
function change(): boolean { value = new Value(); return false; }
function result(): number {
  if (typeof value !== "number" || change()) return 0;
  return value + 1;
}
function main(): void { assert(result() === 8); assert(calls === 1); }
