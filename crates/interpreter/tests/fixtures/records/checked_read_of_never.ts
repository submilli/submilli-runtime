// A record read is checked against its value type (SUB-2284): a `never` value
// type admits no value, though a missing key still reads `undefined`.
function main(): void {
  const empty: Record<string, never> = {};
  const missing: string = "zz";
  assert(empty[missing] === undefined && Object.keys(empty).length === 0);
  const { zz } = empty;
  assert(zz === undefined);
  const lied: Record<string, never> = {};
  const wide = lied as Record<string, unknown>;
  wide["a1"] = 1;
  const key: string = "a1";
  let threw = false;
  try {
    const y: boolean = lied["a1"];
    assert(typeof y === "boolean");
  } catch (e) {
    threw = e instanceof TypeError;
  }
  assert(threw);
  threw = false;
  try {
    const y: boolean = lied[key];
    assert(typeof y === "boolean");
  } catch (e) {
    threw = e instanceof TypeError;
  }
  assert(threw);
  threw = false;
  try {
    const { a1 } = lied;
    assert(typeof a1 === "boolean");
  } catch (e) {
    threw = e instanceof TypeError;
  }
  assert(threw);
}
