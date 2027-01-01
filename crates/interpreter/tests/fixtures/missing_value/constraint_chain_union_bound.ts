// A `?.` that checks a missing receiver typed with a type parameter whose
// constraint is a union reads it through the constraint with room for
// `undefined`, so the `?.` skips a missing value.
interface Named {
  name: string;
}
type Shape = { kind: "a"; x: number } | { kind: "b"; y: string };

function nullable<T extends Named | null>(xs: T[]): string {
  return xs[0]?.name ?? "none";
}

function isB<T extends Shape>(xs: T[]): boolean {
  return xs[0]?.kind === "b";
}

function main(): void {
  assert(nullable([null]) === "none" && nullable([]) === "none", "a nullable constraint");
  assert(nullable([{ name: "n" }]) === "n", "a nullable constraint, present");
  assert(!isB([]) && isB([{ kind: "b", y: "q" }]), "a union of shapes");
}
