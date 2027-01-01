// A private field shadows an inherited private one the way a public field does:
// the typechecker's chain walk stops at the most-derived declaration whatever
// its visibility, so codegen has to agree and share the slot.
class PrivBase {
  private v: string = "pb";
  peek(): string {
    return this.v;
  }
}
class PrivSub extends PrivBase {
  private v: string = "ps";
}

function main(): void {
  assert(new PrivSub().peek() === "ps", "a private field shadows an inherited one");
}
