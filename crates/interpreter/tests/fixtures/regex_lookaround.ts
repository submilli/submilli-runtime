// Lookahead and lookbehind, with the results JavaScript gives.

function text(m: (string | undefined)[] | null): string {
  if (m === null) {
    return "no match";
  }
  return m.map((part) => part ?? "-").join("|");
}

function expect(actual: string, expected: string): void {
  assert(actual === expected, `expected ${expected}, got ${actual}`);
}

function assertions(): void {
  assert(/a(?=b)/.test("ab") && !/a(?=b)/.test("ac"), "lookahead");
  assert(/a(?!b)/.test("ac") && !/a(?!b)/.test("ab"), "negative lookahead");
  assert(/(?<=a)b/.test("ab") && !/(?<=a)b/.test("cb"), "lookbehind");
  assert(/(?<!a)b/.test("cb") && !/(?<!a)b/.test("ab"), "negative lookbehind");
  expect(text(/\d+(?=px)/.exec("10em 20px")), "20");
  expect(text(/(?<=\$)\d+(?:\.\d+)?/.exec("cost $12.50")), "12.50");
  // The text a lookaround reads isn't part of the match, and can lie past it.
  assert("foobar".search(/(?=bar)/) === 3, "an empty match at the lookahead");
  assert(/^(?!.*secret).+$/m.test("a secret\nplain"), "a lookahead to the end of a line");
  const password = /^(?=.*[A-Z])(?=.*\d)(?=.*[^\w\s]).{8,}$/;
  assert(password.test("Passw0rd!") && !password.test("password!"), "several lookaheads");
  assert(/(?<!\w)#\w+(?!\w|;)/.exec("&#39; x#no #tag")?.index === 11, "both sides");
  assert(/(?<=^|,)b(?=,|$)/.test("a,b,c"), "anchors inside a lookaround");
  assert(/(?=A)a/i.test("a") && /(?<=É)x/i.test("éx"), "flags reach inside");
}

function captures(): void {
  expect(text(/(?=(a+))/.exec("baaabac")), "|aaa");
  expect(text(/(?=(a+))a*b/.exec("baaabac")), "aaab|aaa");
  // A lookbehind reads backwards, so its last group is the greedy one.
  expect(text(/(?<=(\d+)(\d+))$/.exec("1053")), "|1|053");
  expect(text(/(?<=(?<c>\w){3})f/.exec("abcdef")), "f|c");
  expect(text(/(.)(?!(x))(.)/.exec("ab")), "ab|a|-|b");
  expect(text(/(?=(?=(a)b)a(b)(?<=(ab)))/.exec("cab")), "|a|b|ab");
  // An optional round that reads nothing doesn't count.
  expect(text(/(?=(abc))*a/.exec("abc")), "a|-");
  expect(text(/(?=(abc))+a/.exec("abc")), "a|abc");
  const named = /(?<=(?<unit>[$€]))(?<amount>\d+)/.exec("€30");
  assert(named?.groups?.unit === "€" && named?.groups?.amount === "30", "named groups");
}

function stringMethods(): void {
  const thousands = /\B(?=(\d{3})+(?!\d))/g;
  expect("1234567".replace(thousands, ","), "1,234,567");
  expect("a1b22".replace(/(?<=([a-z]))\d+/g, "[$1$&]"), "a[a1]b[b22]");
  expect("fooBarBaz".split(/(?=[A-Z])/).join("|"), "foo|Bar|Baz");
  expect("a, b;c".split(/(?<=[,;])\s*/).join("|"), "a,|b;|c");
  expect("x1y2".replace(/[a-z](?=(\d))/g, (m: string, d: unknown) => `${m.toUpperCase()}${String(d)}.`), "X1.1Y2.2");
  expect(text("a1 b2 c".match(/\w(?=\d)/g)), "a|b");
  const found = [...("k=1,j=2".matchAll(/(?<key>\w)(?==(\d))/g))];
  expect(found.map((m) => `${m.index}${text(m)}`).join(" "), "0k|k|1 4j|j|2");
}

function lastIndex(): void {
  // A lookbehind sees the text before `lastIndex`.
  const sticky = /(?<=a)b/y;
  sticky.lastIndex = 1;
  assert(sticky.test("ab") && sticky.lastIndex === 2, "sticky");
  const global = /(?<!\d)\d(?!\d)/g;
  const indexes: number[] = [];
  let m = global.exec("1 22 3");
  while (m !== null) {
    indexes.push(m.index);
    m = global.exec("1 22 3");
  }
  expect(indexes.join(), "0,5");
  // Another input between two calls.
  const ahead = /a(?=b)/;
  assert(ahead.test("ab") && !ahead.test("ac") && ahead.test("ab"), "one regex, several inputs");
}

function unicode(): void {
  expect(text(/(?<=😀)./u.exec("x😀é")), "é");
  assert(/é(?=😀)/.exec("aé😀")?.index === 1, "offsets are code units");
  assert(/(?<!é)b/.exec("éb😀b")?.index === 4, "after an astral character");
  // An empty match steps over a whole character under `u`.
  expect("😀a".replace(/(?=.)/gu, "-"), "-😀-a");
  // Where `lastIndex` is inside a surrogate pair, `u` goes back to its start.
  const inside = /(?<=x)😀/gu;
  inside.lastIndex = 2;
  assert(inside.exec("x😀")?.index === 1, "from the start of the pair");
  // A lone surrogate is a character, and stays as it is.
  const lone = "a\uD83Db";
  assert(/(?<=a)[^a](?=b)/.exec(lone)?.[0] === "\uD83D", "a lone surrogate");
  assert(lone.replace(/(?<=\w)b|a(?!b)/g, "") === "\uD83Db", "next to a lone surrogate");
}

function syntax(): void {
  for (const [source, flags] of [["(?<=a)*b", ""], ["(?=a)*b", "u"], ["(?=a", ""], ["(?<!a))", ""]]) {
    let name = "none";
    try {
      new RegExp(source, flags);
    } catch (error) {
      name = error instanceof SyntaxError ? "SyntaxError" : "other";
    }
    assert(name === "SyntaxError", `${source} is invalid`);
  }
  assert(/(?=a)*b/.test("b"), "JavaScript repeats a lookahead without `u`");
  assert(/[(?=a)]+/.exec("(?=a)")?.[0] === "(?=a)", "not a lookahead in a class");
  assert(String(/a(?=b)/g) === "/a(?=b)/g", "the source is kept");
}

function main(): void {
  assertions();
  captures();
  stringMethods();
  lastIndex();
  unicode();
  syntax();
}
