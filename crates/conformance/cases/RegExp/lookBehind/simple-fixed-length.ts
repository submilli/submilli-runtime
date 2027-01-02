// test262: test/built-ins/RegExp/lookBehind/simple-fixed-length.js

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
  assertMatch("b".match(/^.(?<=a)/), null, "#1");
  assertMatch("boo".match(/^f\w\w(?<=\woo)/), null, "#2");
  assertMatch("fao".match(/^f\w\w(?<=\woo)/), null, "#3");
  assertMatch("foa".match(/^f\w\w(?<=\woo)/), null, "#4");
  assertMatch("a".match(/^.(?<=a)/), ["a"], "#5");
  assertMatch("foo1".match(/^f..(?<=.oo)/), ["foo"], "#6");
  assertMatch("foo2".match(/^f\w\w(?<=\woo)/), ["foo"], "#7");
  assertMatch("abcdef".match(/(?<=abc)\w\w\w/), ["def"], "#8");
  assertMatch("abcdef".match(/(?<=a.c)\w\w\w/), ["def"], "#9");
  assertMatch("abcdef".match(/(?<=a\wc)\w\w\w/), ["def"], "#10");
  assertMatch("abcdef".match(/(?<=a[a-z])\w\w\w/), ["cde"], "#11");
  assertMatch("abcdef".match(/(?<=a[a-z][a-z])\w\w\w/), ["def"], "#12");
  assertMatch("abcdef".match(/(?<=a[a-z]{2})\w\w\w/), ["def"], "#13");
  assertMatch("abcdef".match(/(?<=a{1})\w\w\w/), ["bcd"], "#14");
  assertMatch("abcdef".match(/(?<=a{1}b{1})\w\w\w/), ["cde"], "#15");
  assertMatch("abcdef".match(/(?<=a{1}[a-z]{2})\w\w\w/), ["def"], "#16");
}
