// expect-error: Cannot extend an interface 'Shape'. Did you mean 'implements'?
// expect-help: can only `extends` another class
interface Shape {
  area(): number;
}

class Circle extends Shape {}

function main(): void {}
