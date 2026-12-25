// A function is an object to `in`: a property it doesn't have is absent. A
// `Uint8Array` has its indices and its interface's members.
interface Handler {
  (key: string): number | undefined;
}

function size(key: string): number | undefined {
  return key.length;
}

function has(value: unknown, key: string): boolean {
  return (typeof value === "object" && value !== null) || typeof value === "function" ? key in value : false;
}

function main(): void {
  const handler: Handler = size;
  const either: Handler | { z: number } = handler;
  assert(!("z" in either), "a function has no `z`");
  assert(has(size, "length"), "a function has a `length`");
  assert(!has((x: number): number => x, "z"), "an arrow function");
  assert(has(Number, "MAX_VALUE") && !has(Number, "z"), "a constructor has its static members");
  assert(has(Object.assign((x: number): number => x, { z: 1 }), "z"), "an assigned property");

  const bytes = new Uint8Array(2);
  assert(has(bytes, "0") && has(bytes, "1"), "a byte's index");
  assert(!has(bytes, "2") && !has(bytes, "-1") && !has(bytes, "01"), "no byte there");
  assert(has(bytes, "length") && has(bytes, "slice") && !has(bytes, "z"), "a member");
  assert(!has(new Uint8Array(0), "0"), "an empty array has no index");
}
