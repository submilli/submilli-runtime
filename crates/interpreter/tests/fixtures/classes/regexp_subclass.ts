// A class can extend `RegExp`: `super` compiles the pattern, the inherited
// methods and getters run on it, an override can call `super`, and the
// instance prints, serializes and passes to the string methods as a regex.
class Words extends RegExp {
  constructor(flags?: string) {
    super("\\w+", flags);
  }

  count(text: string): number {
    return text.match(this)?.length ?? 0;
  }
}

class Folded extends RegExp {
  test(text: string): boolean {
    return super.test(text.toLowerCase());
  }
}

function main(): void {
  const words = new Words("g");
  assert(words instanceof Words && words instanceof RegExp, "a subclass instance is a RegExp");
  assert(words.source === "\\w+" && words.flags === "g" && words.global, "inherited getters");
  assert(words.count("a bb ccc") === 3, "the instance is a regex to String#match");
  assert(String(words) === "/\\w+/g" && `${words}` === "/\\w+/g", "inherited toString");
  assert(JSON.stringify(words) === "{}", "inherited JSON");
  assert(Object.keys(words).length === 0, "the internal slot is not a property");

  assert(words.test("zz") && words.lastIndex === 2, "inherited test advances lastIndex");
  words.lastIndex++;
  assert(words.lastIndex === 3, "lastIndex is writable through a subclass");
  words.lastIndex = 0;
  assert("a b".replace(words, "X") === "X X", "replace takes the subclass instance");

  const folded = new Folded("abc");
  assert(folded.test("ABC") && !folded.test("x"), "an override calls super.test");
  assert("xABCx".search(folded) === -1, "String#search runs the regex, not the override");

  const copy = new RegExp(words);
  assert(!(copy instanceof Words) && copy instanceof RegExp, "new RegExp(sub) makes a RegExp");
  assert(copy.source === "\\w+" && copy.flags === "g", "with the same source and flags");
  const called = RegExp(words);
  assert(called !== words && !(called instanceof Words), "RegExp(sub) copies a subclass instance");
}
