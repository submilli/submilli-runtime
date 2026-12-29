// An optional class member against a required interface property renders the same
// type on both sides, so the diagnostic has to name the optionality.
// expect-error: Class 'Base' incorrectly implements interface 'Shape'.
// expect-help: member `area` is optional
// expect-help: drop the `?` on the class
// expect-error: Type 'Base' is not assignable to type 'Shape'.
interface Shape {
  area: number;
}

class Base implements Shape {
  area?: number;
}

function main(): void {
  const s: Shape = new Base();
  console.log(`${s.area}`);
}
