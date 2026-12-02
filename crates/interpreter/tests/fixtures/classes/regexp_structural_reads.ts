// A `RegExp` read through a structural type, or through `unknown`, finds its
// getters and methods by name, as any class instance's.
interface HasSource {
  readonly source: string;
}

interface Tester {
  test(text: string): boolean;
  lastIndex: number;
}

function sourceOf(value: HasSource): string {
  return value.source;
}

function main(): void {
  const re = /a+/g;
  assert(sourceOf(re) === "a+", "a getter through an interface");
  const tester: Tester = re;
  assert(tester.test("baa") && tester.lastIndex === 3, "a method through an interface");
  tester.lastIndex = 0;
  assert(re.lastIndex === 0, "a setter through an interface");

  const held: unknown = re;
  const viewed = held as { readonly flags: string };
  assert(viewed.flags === "g", "a checked cast reads the getter");
}
