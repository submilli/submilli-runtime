// test262: test/built-ins/Object/assign/Override.js
// Adaptation: Object.keys replaces getOwnPropertyNames; all properties here are enumerable.
// String keys replace numeric index spelling. An unknown-valued record view
// observes overwrites without imposing intersected source property types.
function main(): void {
  interface Value { a: number | string }
  const target: Value = { a: 1 };
  const text: Value = { a: "c" };
  const last: Value = { a: 5 };
  const result = Object.assign(target, "1a2c3", text, undefined, { b: 6 }, null, 125, last) as Record<string, unknown>;
  assertSameValue(Object.keys(result).length, 7, "The length should be 7 in the final object.");
  assertSameValue(result.a, 5, "The value should be {a:5}.");
  assertSameValue(result["0"], "1", "first character");
  assertSameValue(result["1"], "a", "second character");
  assertSameValue(result["2"], "2", "third character");
  assertSameValue(result["3"], "c", "fourth character");
  assertSameValue(result["4"], "3", "fifth character");
  assertSameValue(result.b, 6, "The value should be {b:6}.");
}
