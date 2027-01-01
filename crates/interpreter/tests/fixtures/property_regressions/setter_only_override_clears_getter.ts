// Redeclaring only the setter of an inherited accessor replaces the prototype
// descriptor and clears the inherited getter.
class Parent {
  private held: string = "initial";
  get note(): string {
    return this.held;
  }
  set note(value: string) {
    this.held = value;
  }
}

class SetterOnlyChild extends Parent {
  last: string = "";
  set note(value: string) {
    this.last = value;
  }
}

function main(): void {
  const setterOnly = new SetterOnlyChild();
  const asParent: Parent = setterOnly;
  asParent.note = "updated";
  assert(setterOnly.last === "updated", "setter-only override handles writes");
  assert(
    (asParent.note as unknown) === undefined,
    "setter-only override clears the inherited getter",
  );
}
