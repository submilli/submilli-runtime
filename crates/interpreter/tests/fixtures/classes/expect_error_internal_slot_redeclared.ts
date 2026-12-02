// A subclass can't declare a member named as a built-in class's internal slot:
// the slot is private to the prelude.
//
// expect-error: redeclares a field that is private to another module
class Shadowed extends Map<string, number> {
  "[[MapData]]": number = 5;
}

function main(): void {
  new Shadowed();
}
