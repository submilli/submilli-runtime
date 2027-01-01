// A `?.` on a direct element read typed with a constrained type parameter
// proves the element present, so a discriminant test through it narrows the
// bound's members at a later read of the element.
type Shape = { kind: "a"; x: number } | { kind: "b"; y: string };

function discriminant<T extends Shape>(xs: T[]): string {
  if (xs[0]?.kind === "b") return "y" + xs[0].y;
  return "no";
}

function main(): void {
  assert(discriminant([{ kind: "b", y: "q" }]) === "yq", "a discriminant on a direct read");
  assert(discriminant([{ kind: "a", x: 1 }]) === "no", "another discriminant");
  assert(discriminant([]) === "no", "a discriminant on a missing element");
}
