// A stored condition narrows only a constant reference, through an
// unannotated `const`, as in TypeScript: each test below reads the declared
// type.
// expect-error: Property 'length' does not exist on type 'number | string'.
// expect-error: Property 'radius' does not exist on type 'Shape'.
// expect-error-count: 5
// expect-error: Property 'radius' does not exist on type '{ kind: "square"; side: number }'.
type Shape = { kind: "circle"; radius: number } | { kind: "square"; side: number };

function assignedLater(box: { readonly value: string | number }): number {
  const isString = typeof box.value === "string";
  box = { value: 42 };
  return isString ? box.value.length : 0;
}

function annotatedAlias(shape: Shape): number {
  const isCircle: boolean = shape.kind === "circle";
  return isCircle ? shape.radius : 0;
}

function mutableAlias(shape: Shape): number {
  let isCircle = shape.kind === "circle";
  return isCircle ? shape.radius : 0;
}

function reassignedTarget(shape: Shape): number {
  const isCircle = shape.kind === "circle";
  shape = { kind: "square", side: 1 };
  return isCircle ? shape.radius : 0;
}

function mutableField(outer: { shape: Shape }): number {
  const isCircle = outer.shape.kind === "circle";
  return isCircle ? outer.shape.radius : 0;
}

function main(): void {}
