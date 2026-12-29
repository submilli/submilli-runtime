// Three levels: each member is attributed to the class that declares it, and an
// override is attributed to the overriding class, not the one it shadows.
// expect-error: Property 'nope' does not exist on type 'C'.
// expect-help: class C extends B
// expect-help: static kind: string;  // from A
// expect-help: a: number;  // from A
// expect-help: b: string;  // from B
// expect-help: shared(): string;  // from B
// expect-help: onlyA(): number;  // from A
class A {
  static kind: string = "a";
  a: number = 1;
  shared(): string {
    return "A";
  }
  onlyA(): number {
    return 1;
  }
}

class B extends A {
  b: string = "b";
  shared(): string {
    return "B";
  }
}

class C extends B {}

function main(): void {
  const c = new C();
  console.log(`${c.nope}`);
}
