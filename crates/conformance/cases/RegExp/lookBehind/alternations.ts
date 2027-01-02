// test262: test/built-ins/RegExp/lookBehind/alternations.js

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
  assertMatch("xabcd".match(/.*(?<=(..|...|....))(.*)/), ["xabcd", "cd", ""], "#1");
  assertMatch("xabcd".match(/.*(?<=(xx|...|....))(.*)/), ["xabcd", "bcd", ""], "#2");
  assertMatch("xxabcd".match(/.*(?<=(xx|...))(.*)/), ["xxabcd", "bcd", ""], "#3");
  assertMatch("xxabcd".match(/.*(?<=(xx|xxx))(.*)/), ["xxabcd", "xx", "abcd"], "#4");
}
