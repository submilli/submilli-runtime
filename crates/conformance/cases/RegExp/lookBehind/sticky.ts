// test262: test/built-ins/RegExp/lookBehind/sticky.js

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
  const re1 = /(?<=^(\w+))def/g;
  assertMatch(re1.exec("abcdefdef"), ["def", "abc"], "#1");
  assertMatch(re1.exec("abcdefdef"), ["def", "abcdef"], "#2");
  const re2 = /\Bdef/g;
  assertMatch(re2.exec("abcdefdef"), ["def"], "#3");
  assertMatch(re2.exec("abcdefdef"), ["def"], "#4");
}
