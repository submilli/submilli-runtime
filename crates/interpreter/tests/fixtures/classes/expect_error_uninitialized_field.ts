// expect-error: Property 'count' has no initializer and is not definitely assigned in the constructor.
// expect-help: give it an initializer (`count: T = …`) or assign `this.count` in the constructor
class Broken {
  name: string;
  count: number;
  constructor(name: string) {
    this.name = name;
    // `count` is never assigned and has no initializer.
  }
}

function main(): void {
  const b = new Broken("x");
  assert(b.name === "x");
}
