// `flatMap` adds the elements of an array its callback returns, writable or
// read-only, and any other result as one element.
interface Query { readonly events: readonly string[]; readonly ok: boolean }

class Tag {
  constructor(readonly name: string) {}
}

const queries: Query[] = [
  { events: ["a", "b"], ok: true },
  { events: ["c"], ok: false },
];
const frozen: readonly Query[] = queries;
const ns = [1, 2];

function flatten<T>(values: (T | T[])[]): T[] {
  return values.flatMap((value) => value);
}

function flattenEvents(from: readonly Query[]): string[] {
  return from.flatMap((q): readonly string[] => q.events);
}

function main(): void {
  assert(queries.flatMap((q) => q.events).join() === "a,b,c", "read-only results");
  assert(frozen.flatMap((q) => q.events).join() === "a,b,c", "read-only results of a read-only array");
  assert(frozen.flatMap((q) => [...q.events, "z"]).join() === "a,b,z,c,z", "writable results of a read-only array");
  assert(queries.flatMap((q) => q.ok ? q.events.join("") : []).join() === "ab", "a value or an array");
  assert(frozen.flatMap((q) => q.events.length).join() === "2,1", "single values of a read-only array");

  const events: string[] = queries.flatMap((q) => q.events);
  assert(events.join() === "a,b,c", "read-only results with a known element type");
  const some: string[] = queries.flatMap((q) => q.ok ? q.events : []);
  assert(some.join() === "a,b", "a read-only or a writable array");
  const joined: string[] = queries.flatMap((q) => q.ok ? q.events : q.events.length + "");
  assert(joined.join() === "a,b,1", "a read-only array or a value");
  assert(queries.flatMap<string>((q) => q.events).join() === "a,b,c", "read-only results with a type argument");
  const nestedEvents: string[] = [queries, queries].flatMap((qs) => qs.flatMap((q) => q.events));
  assert(nestedEvents.join() === "a,b,c,a,b,c", "read-only results of a nested flatMap");
  const tables: { readonly rows: readonly (readonly number[])[] }[] = [{ rows: [[1], [2, 3]] }];
  const rows: (readonly number[])[] = tables.flatMap((table) => table.rows);
  assert(JSON.stringify(rows) === "[[1],[2,3]]", "read-only elements of read-only results");
  assert(flattenEvents(frozen).join() === "a,b,c", "read-only results returned");

  const strings: string[] = ns.flatMap((n) => "ab");
  assert(strings.length === 2 && strings[1] === "ab", "a string is one element");

  const nested: number[][] = ns.flatMap((n) => [[n]]);
  assert(JSON.stringify(nested) === "[[1],[2]]", "one level only");
  const pairs = ns.flatMap((n): readonly [string, number] => ["p", n]);
  assert(JSON.stringify(pairs) === '["p",1,"p",2]', "tuples");

  const either: (string | null)[] = ns.flatMap((n) => n > 1 ? [null] : ["a"]);
  assert(JSON.stringify(either) === '["a",null]', "arrays of different elements");

  const missing: (number | undefined)[] = ns.flatMap((n) => n === 1 ? undefined : [undefined, n]);
  assert(missing.length === 3 && missing[0] === undefined && missing[2] === 2, "undefined");
  const nulls: (number | null)[] = ns.flatMap((n) => n === 1 ? null : [null, n]);
  assert(JSON.stringify(nulls) === "[null,null,2]", "null");

  const tags: Tag[] = ns.flatMap((n) => n === 1 ? new Tag("one") : [new Tag("two")]);
  assert(tags.map((tag) => tag.name).join() === "one,two", "objects");
  const bytes: Uint8Array[] = ns.flatMap((n) => new Uint8Array(n));
  assert(bytes.length === 2 && bytes[1].length === 2, "bytes are one element");
  const sets: Set<number>[] = ns.flatMap((n) => new Set([n, 9]));
  assert(sets.length === 2 && sets[1].has(2), "a Set is one element");

  assert(flatten<number>([1, [2, 3]]).join() === "1,2,3", "generic elements");
  const named = (n: number): number | number[] => n > 1 ? [n, n] : n;
  assert(ns.flatMap(named).join() === "1,2,2", "a named callback");
}
