// test262: test/built-ins/RegExp/lookBehind/start-of-line.js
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
  assertMatch("abcdef".match(/(?<=^[^a-c]{3})def/), null, "#1");
  assertMatch("foooo".match(/"^foooo(?<=^o+)$/), null, "#2");
  assertMatch("foooo".match(/"^foooo(?<=^o*)$/), null, "#3");
  assertMatch("abcdef".match(/(?<=^abc)def/), ["def"], "#4");
  assertMatch("abcdef".match(/(?<=^[a-c]{3})def/), ["def"], "#5");
  assertMatch("xyz\nabcdef".match(/(?<=^[a-c]{3})def/m), ["def"], "#6");
  assertMatch("ab\ncd\nefg".match(/(?<=^)\w+/gm), ["ab", "cd", "efg"], "#7");
  assertMatch("ab\ncd\nefg".match(/\w+(?<=$)/gm), ["ab", "cd", "efg"], "#8");
  assertMatch("ab\ncd\nefg".match(/(?<=^)\w+(?<=$)/gm), ["ab", "cd", "efg"], "#9");
  assertMatch("foo".match(/^foo(?<=^fo+)$/), ["foo"], "#10");
  assertMatch("foooo".match(/^foooo(?<=^fo*)/), ["foooo"], "#11");
  assertMatch("abcdefdef".match(/(?<=^\w+)def/), ["def"], "#15");
  assertMatch("abcdefdef".match(/(?<=^\w+)def/g), ["def", "def"], "#16");
}
