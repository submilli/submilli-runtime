// expect-error: Class 'Circle' incorrectly implements interface 'Shape'.
// expect-help: does not implement
// expect-help: member `area` has an incompatible signature
// expect-help: Circle.area
// `Circle.area` returns `string`, but `Shape.area` is declared to return
// `number`. The member exists but its signature is incompatible; the diagnostic
// lifts the class's actual signature alongside the interface's expected one.
interface Shape {
  area(): number;
}

class Circle implements Shape {
  area(): string {
    return "nope";
  }
}

function main(): void {}
