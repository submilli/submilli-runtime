// The own enumerable properties of a `Uint8Array` are its bytes, by index.
function spreadOf(value: {}): string {
  return String(JSON.stringify({ ...value }));
}

function main(): void {
  const bytes = new Uint8Array([7, 0, 255]);
  let visited = "";
  for (const key in bytes) visited += key;
  assert(visited === "012", "for…in visits each index");
  assert(JSON.stringify(Object.keys(bytes)) === "[\"0\",\"1\",\"2\"]", "keys");
  assert(JSON.stringify(Object.values(bytes)) === "[7,0,255]", "values");
  assert(JSON.stringify(Object.entries(bytes)) === "[[\"0\",7],[\"1\",0],[\"2\",255]]", "entries");
  assert(Object.keys(new Uint8Array(0)).length === 0, "an empty array has none");

  assert(spreadOf(bytes) === "{\"0\":7,\"1\":0,\"2\":255}", "a spread copies the bytes");
  assert(JSON.stringify(Object.assign({}, bytes)) === "{\"0\":7,\"1\":0,\"2\":255}", "and so does assign");
  assert(JSON.stringify(Object.assign([1, 2, 3, 4], bytes)) === "[7,0,255,4]", "onto an array");

  assert(JSON.stringify({ ...(bytes as {}), "1": 5 }) === "{\"0\":7,\"1\":5,\"2\":255}", "a later key wins");
  const { ...rest } = bytes as {};
  assert(JSON.stringify(rest) === "{\"0\":7,\"1\":0,\"2\":255}", "object rest");
  assert(JSON.stringify(Object.fromEntries(Object.entries(bytes))) === "{\"0\":7,\"1\":0,\"2\":255}", "entries and back");

  assert(Object.hasOwn(bytes, "0") && Object.hasOwn(bytes, "2"), "each index is own");
  assert(!Object.hasOwn(bytes, "3") && !Object.hasOwn(bytes, "01"), "no other index");
  assert(!Object.hasOwn(bytes, "length"), "`length` is a getter of the prototype");

  const copy = Object.values(bytes);
  bytes[0] = 1;
  assert(copy[0] === 7, "values are copies");
}
