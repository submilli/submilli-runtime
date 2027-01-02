// test262: test/built-ins/RegExp/lookahead-quantifier-match-groups.js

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
  assertMatch("abc".match(/(?:(?=(abc)))a/), ["a", "abc"], "unquantified");
  assertMatch("abc".match(/(?:(?=(abc)))?a/), ["a", undefined], "? quantifier");
  assertMatch("abc".match(/(?:(?=(abc))){1,1}a/), ["a", "abc"], "{1,1} quantifier");
  assertMatch("abc".match(/(?:(?=(abc))){0,1}a/), ["a", undefined], "{0,1} quantifier");
}
