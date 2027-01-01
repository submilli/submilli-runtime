// Inheriting an accessor without redeclaring it satisfies an interface, and
// redeclaring both halves replaces the inherited ones.
interface Bag {
  note: string;
}

class Parent {
  private held: string = "initial";
  get note(): string {
    return this.held;
  }
  set note(value: string) {
    this.held = value;
  }
}

class InheritingChild extends Parent implements Bag {}

class OverridingChild extends Parent {
  last: string = "";
  get note(): string {
    return `child ${this.last}`;
  }
  set note(value: string) {
    this.last = value;
  }
}

function main(): void {
  const bag: Bag = new InheritingChild();
  assert(bag.note === "initial", "unmodified inherited getter satisfies interface");

  const overriding = new OverridingChild();
  const asParent: Parent = overriding;
  asParent.note = "updated";
  assert(overriding.last === "updated", "the override handles writes");
  assert(asParent.note === "child updated", "the override handles reads");
}
