// test262: test/built-ins/RegExp/S15.10.2.8_A2_T6.js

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
  const executed = /(\.(?!com|org)|\/)/.exec("ah.info");
  assertMatch(executed, [".", "."], "match");
  assertSameValue(executed?.index, 2, "index");
}
