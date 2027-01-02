// test262: test/built-ins/RegExp/named-groups/lookbehind.js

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
  assertMatch("abcdef".match(/(?<=(?<a>\w){3})f/u), ["f", "c"], "#1");
  assertSameValue("abcdef".match(/(?<=(?<a>\w){3})f/u)?.groups?.a, "c", "#2");
  assertSameValue("abcdef".match(/(?<=(?<a>\w){4})f/u)?.groups?.a, "b", "#3");
  assertSameValue("abcdef".match(/(?<=(?<a>\w)+)f/u)?.groups?.a, "a", "#4");
  assertMatch("abcdef".match(/(?<=(?<a>\w){6})f/u), null, "#5");
  assertMatch("abcdef".match(/((?<=\w{3}))f/u), ["f", ""], "#6");
  assertMatch("abcdef".match(/(?<a>(?<=\w{3}))f/u), ["f", ""], "#7");
  assertMatch("abcdef".match(/(?<!(?<a>\d){3})f/u), ["f", undefined], "#8");
  assertMatch("abcdef".match(/(?<!(?<a>\D){3})f/u), null, "#9");
  assertMatch("abcdef".match(/(?<!(?<a>\D){3})f|f/u), ["f", undefined], "#10");
  assertMatch("abcdef".match(/(?<a>(?<!\D{3}))f|f/u), ["f", undefined], "#11");
  assertMatch("abcdef".match(/(?<=(?<a>\w){3})f/), ["f", "c"], "#12");
  assertSameValue("abcdef".match(/(?<=(?<a>\w){3})f/)?.groups?.a, "c", "#13");
  assertSameValue("abcdef".match(/(?<=(?<a>\w){4})f/)?.groups?.a, "b", "#14");
  assertSameValue("abcdef".match(/(?<=(?<a>\w)+)f/)?.groups?.a, "a", "#15");
  assertMatch("abcdef".match(/(?<=(?<a>\w){6})f/), null, "#16");
  assertMatch("abcdef".match(/((?<=\w{3}))f/), ["f", ""], "#17");
  assertMatch("abcdef".match(/(?<a>(?<=\w{3}))f/), ["f", ""], "#18");
  assertMatch("abcdef".match(/(?<!(?<a>\d){3})f/), ["f", undefined], "#19");
  assertMatch("abcdef".match(/(?<!(?<a>\D){3})f/), null, "#20");
  assertMatch("abcdef".match(/(?<!(?<a>\D){3})f|f/), ["f", undefined], "#21");
  assertMatch("abcdef".match(/(?<a>(?<!\D{3}))f|f/), ["f", undefined], "#22");
  const names = /(?<=(?<fst>.)|(?<snd>.))/u.exec("abcd")?.groups ?? {};
  assertCompareArray(Object.keys(names), ["fst", "snd"], "group names");
}
