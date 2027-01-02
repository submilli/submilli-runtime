// test262: test/built-ins/RegExp/S15.10.2.8_A2_T2.js

function assertMatch(
  actual: (string | undefined)[] | null,
  expected: (string | undefined)[] | null,
  message: string,
): void {
  if (actual === null || expected === null) {
    assert(actual === expected, `${message}: one of the two is no match`);
    return;
  }
  assertSameValue(actual.length, expected.length, message);
  for (let i = 0; i < expected.length; i++) {
    assertSameValue(actual[i], expected[i], `${message} [${i}]`);
  }
}

function main(): void {
  const executed = /Java(?!Script)([A-Z]\w*)/.exec("using of JavaBeans technology");
  assertMatch(executed, ["JavaBeans", "Beans"], "match");
  assertSameValue(executed?.index, 9, "index");
}
