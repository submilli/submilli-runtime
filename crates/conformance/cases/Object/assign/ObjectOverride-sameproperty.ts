// test262: test/built-ins/Object/assign/ObjectOverride-sameproperty.js
function main(): void {
  interface Value { a: number | string }
  const target: Value = { a: 1 };
  const second: Value = { a: 2 };
  const third: Value = { a: "c" };
  const result = Object.assign(target, second, third);
  assertSameValue(result.a, "c", "The value should be c.");
}
