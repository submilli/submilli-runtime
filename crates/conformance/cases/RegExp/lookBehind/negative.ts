// test262: test/built-ins/RegExp/lookBehind/negative.js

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
  assertMatch("abcdef".match(/(?<!abc)\w\w\w/), ["abc"], "#1");
  assertMatch("abcdef".match(/(?<!a.c)\w\w\w/), ["abc"], "#2");
  assertMatch("abcdef".match(/(?<!a\wc)\w\w\w/), ["abc"], "#3");
  assertMatch("abcdef".match(/(?<!a[a-z])\w\w\w/), ["abc"], "#4");
  assertMatch("abcdef".match(/(?<!a[a-z]{2})\w\w\w/), ["abc"], "#5");
  assertMatch("abcdef".match(/(?<!abc)def/), null, "#6");
  assertMatch("abcdef".match(/(?<!a.c)def/), null, "#7");
  assertMatch("abcdef".match(/(?<!a\wc)def/), null, "#8");
  assertMatch("abcdef".match(/(?<!a[a-z][a-z])def/), null, "#9");
  assertMatch("abcdef".match(/(?<!a[a-z]{2})def/), null, "#10");
  assertMatch("abcdef".match(/(?<!a{1}b{1})cde/), null, "#11");
  assertMatch("abcdef".match(/(?<!a{1}[a-z]{2})def/), null, "#12");
}
