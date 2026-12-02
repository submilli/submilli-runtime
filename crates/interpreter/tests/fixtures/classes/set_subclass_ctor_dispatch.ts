// As in JavaScript, `new Sub(values)` adds each value through `this.add`, so
// a subclass's override sees them; the set algebra builds plain sets.
class Tags extends Set<string> {
  add(value: string): Set<string> {
    return super.add(value.toLowerCase());
  }
}

function main(): void {
  const tags = new Tags(["A", "b", "B"]);
  assert(tags.size === 2, "the constructor's values went through the override");
  assert(tags.has("a") && tags.has("b") && !tags.has("A"), "lower-cased");
  tags.add("C");
  assert(tags.has("c"), "a later add");
  assert(Array.from(tags).join(",") === "a,b,c", "insertion order");
  assert(tags instanceof Tags && tags instanceof Set, "a Tags is a Set");
  const union = tags.union(new Set<string>(["d"]));
  assert(union.size === 4, "the algebra reads the subclass");
  assert(union instanceof Set && !(union instanceof Tags), "and builds a plain Set");
  assert(String(tags) === "[object Set]", "the built-in string form");
}
