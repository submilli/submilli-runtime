// test262: test/built-ins/RegExp/lookBehind/captures.js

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
  const str = "abcdef";
  assertMatch(str.match(/(?<=(c))def/), ["def", "c"], "#1");
  assertMatch(str.match(/(?<=(\w{2}))def/), ["def", "bc"], "#2");
  assertMatch(str.match(/(?<=(\w(\w)))def/), ["def", "bc", "c"], "#3");
  assertMatch(str.match(/(?<=(\w){3})def/), ["def", "a"], "#4");
  assertMatch(str.match(/(?<=(bc)|(cd))./), ["d", "bc", undefined], "#5");
  assertMatch(str.match(/(?<=([ab]{1,2})\D|(abc))\w/), ["c", "a", undefined], "#6");
  assertMatch(str.match(/\D(?<=([ab]+))(\w)/), ["ab", "a", "b"], "#7");
  assertMatch(str.match(/(?<=b|c)\w/g), ["c", "d"], "#8");
  assertMatch(str.match(/(?<=[b-e])\w{2}/g), ["cd", "ef"], "#9");
}
