// test262: test/built-ins/RegExp/lookBehind/greedy-loop.js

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
  assertMatch("abbbbbbc".match(/(?<=(b+))c/), ["c", "bbbbbb"], "#1");
  assertMatch("ab1234c".match(/(?<=(b\d+))c/), ["c", "b1234"], "#2");
  assertMatch("ab12b23b34c".match(/(?<=((?:b\d{2})+))c/), ["c", "b12b23b34"], "#3");
}
