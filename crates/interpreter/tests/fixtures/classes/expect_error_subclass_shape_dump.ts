// A subclass that declares nothing of its own still has everything it inherits;
// the shape dump has to show it rather than printing an empty body.
// expect-error: Property 'nope' does not exist on type 'Sub'.
// expect-help: class Sub extends Base
// expect-help: x: number;  // from Base
// expect-help: foo(): number;  // from Base
class Base {
  x: number = 1;
  foo(): number {
    return this.x;
  }
}

class Sub extends Base {}

function main(): void {
  const s = new Sub();
  console.log(`${s.nope}`);
}
