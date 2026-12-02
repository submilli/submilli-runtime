// `RegExp` is a class, so `instanceof` tests it like any class: it narrows a
// union holding a regex, reads through `unknown`, and backs a guard.
function src(x: RegExp | { source: string }): string {
  return x instanceof RegExp ? x.flags : x.source;
}

function pattern(x: string | RegExp): string {
  return x instanceof RegExp ? `re:${x.source}` : `text:${x}`;
}

function isRegExp(value: unknown): value is RegExp {
  return value instanceof RegExp;
}

function main(): void {
  assert(src(/a/gi) === "gi", "narrows the union to the regex");
  assert(src({ source: "s" }) === "s", "narrows the union to the object");
  assert(pattern(/b+/) === "re:b+" && pattern("b") === "text:b", "string | RegExp");

  const built = new RegExp("c", "y");
  const called = RegExp("d");
  assert(built instanceof RegExp && called instanceof RegExp, "both constructions make a RegExp");
  assert(RegExp(built) === built, "RegExp(re) returns the same regex");

  const values: unknown[] = [/x/, built, {}, [], "x", 1, null, undefined, { source: "x", flags: "" }];
  let regexes = 0;
  for (const value of values) {
    if (isRegExp(value)) regexes = regexes + 1;
  }
  assert(regexes === 2, "nothing else is a RegExp");

  const held: unknown = /e(f)/g;
  if (held instanceof RegExp) {
    assert(held.global && held.source === "e(f)", "narrowing unknown reads the regex");
    assert(held.exec("xef")?.index === 1 && held.lastIndex === 3, "and runs it");
  } else {
    assert(false, "a regex held as unknown is a RegExp");
  }
  assert(typeof held === "object" && String(held) === "/e(f)/g", "typeof and String");
  assert(JSON.stringify(held) === "{}" && Object.keys(built).length === 0, "no own property shows");
}
