// test262: test/built-ins/RegExp/lookBehind/word-boundary.js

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
  assertMatch("abc def".match(/(?<=\b)[d-f]{3}/), ["def"], "#1");
  assertMatch("ab cdef".match(/(?<=\B)\w{3}/), ["def"], "#2");
  assertMatch("ab cdef".match(/(?<=\B)(?<=c(?<=\w))\w{3}/), ["def"], "#3");
  assertMatch("abcdef".match(/(?<=\b)[d-f]{3}/), null, "#4");
}
