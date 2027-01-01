// A guard on untyped data whose body narrows only to `object` takes plain data
// for a record, as in tsc.
type Rec = { [k: string]: unknown };
function isRec(v: unknown): v is Rec {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}
const isRecArrow = (v: unknown): v is Rec => typeof v === "object" && v !== null;
function isRecOrNull(v: object | null): v is Rec {
  return v !== null;
}
function isCapturedRec(v: unknown): v is Rec {
  const read = (): unknown => v;
  assert(read() === v, "the closure reads the parameter");
  return typeof v === "object" && v !== null;
}

export function main(): void {
  const raw: unknown = JSON.parse('[{"a":1},"s",[1],null,{"b":{"c":2}}]');
  const items: unknown[] = Array.isArray(raw) ? raw : [];
  const recs: Rec[] = items.filter(isRec);
  assert(recs.length === 2, "filter keeps the plain objects");
  assert(recs[0]?.["a"] === 1, "a kept record reads its fields");
  assert(isRecArrow({}), "arrow guard accepts a plain object");
  assert(!isRec("s"), "a string is not a record");
  // A Map is a class instance, an object with no own keys, as in tsc.
  assert(isRec(new Map<string, number>()), "a Map is a record");
  assert(isRecOrNull({ a: 1 }) && !isRecOrNull(null), "an `object | null` parameter");
  assert(isCapturedRec({}) && !isCapturedRec(1), "a parameter a closure captures");
}
