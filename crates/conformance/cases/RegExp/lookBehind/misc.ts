// test262: test/built-ins/RegExp/lookBehind/misc.js
// Left out: the rows with a backreference.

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
  assertMatch("abcdef".match(/(?<=$abc)def/), null, "#1");
  assertMatch("fno".match(/^f.o(?<=foo)$/), null, "#2");
  assertMatch("foo".match(/^foo(?<!foo)$/), null, "#3");
  assertMatch("foo".match(/^f.o(?<!foo)$/), null, "#4");
  assertMatch("foo".match(/^foo(?<=foo)$/), ["foo"], "#5");
  assertMatch("foo".match(/^f.o(?<=foo)$/), ["foo"], "#6");
  assertMatch("fno".match(/^f.o(?<!foo)$/), ["fno"], "#7");
  assertMatch("foooo".match(/^foooo(?<=fo+)$/), ["foooo"], "#8");
  assertMatch("foooo".match(/^foooo(?<=fo*)$/), ["foooo"], "#9");
}
