// A class's optional method is an assignable field, also through a base class
// type: the written function takes the place of a subclass's method.
class Base {
  f?(x: number): number;
  run(): string {
    return this.f === undefined ? "none" : String(this.f(2));
  }
}

class Filled extends Base {
  f(x: number): number {
    return x * 10;
  }
}

function main(): void {
  const filled = new Filled();
  assert(filled.run() === "20");
  const base: Base = filled;
  base.f = (x: number): number => -x;
  assert(filled.f(5) === -5 && filled.run() === "-2");
}
