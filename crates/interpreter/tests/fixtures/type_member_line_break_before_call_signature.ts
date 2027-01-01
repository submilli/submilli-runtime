// A line break ends a field's type before `(`, as in TypeScript: `(` on the next
// line starts a call signature.
interface Lookup {
  size: number
  (key: string): number
}

function main(): void {
  const lookup: Lookup = Object.assign((key: string): number => key.length, { size: 2 });
  assert(lookup("abc") === 3 && lookup.size === 2, "a field and a call signature");
}
