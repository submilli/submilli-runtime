// SUB-1822: as in tsc, a ReadonlyMap or ReadonlySet can't be changed, and it
// doesn't stand where a Map or Set is expected.
// expect-error: Property 'set' does not exist on type 'ReadonlyMap<string, number>'.
// expect-help: cannot call `set` on `ReadonlyMap<string, number>`
// expect-error: Property 'add' does not exist on type 'ReadonlySet<number>'.
// expect-help: cannot call `add` on `ReadonlySet<number>`
// expect-error: Property 'clear' does not exist on type 'ReadonlySet<number>'.
// expect-help: cannot call `clear` on `ReadonlySet<number>`
// expect-error: Type 'ReadonlySet<number>' is not assignable to type 'Set<number>'.
function main(): void {
  const m: ReadonlyMap<string, number> = new Map();
  m.set("a", 1);
  const s: ReadonlySet<number> = new Set();
  s.add(1);
  s.clear();
  const writable: Set<number> = s;
}
