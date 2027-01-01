// A function expression in a `toString` field sees the object as `this` when a
// conversion calls it.
function main(): void {
  const self = {
    x: 2,
    toString: function (): string {
      return "x=" + String(this.x);
    },
  };
  assert(String(self) === "x=2", "a toString function expression's this");
  assert([self, self].join("|") === "x=2|x=2", "a function expression's this through join");
}
