// A subclass's override of a RegExp method is what a call on the instance
// runs. The inherited built-ins read the regex's own state, not the
// overrides: `test` doesn't call an overridden `exec`, and `toString`
// doesn't read an overridden `source` (JavaScript's do; both are documented
// divergences).
class Counted extends RegExp {
  calls: number = 0;
  exec(text: string): RegExpExecArray | null {
    this.calls = this.calls + 1;
    return super.exec(text);
  }
}

class Renamed extends RegExp {
  get source(): string {
    return "renamed";
  }
}

function main(): void {
  const counted = new Counted("a");
  assert(counted.exec("a")?.index === 0 && counted.calls === 1, "the override runs");
  assert(counted.test("a") && counted.calls === 1, "`test` reads the regex itself");

  const renamed = new Renamed("x", "g");
  assert(renamed.source === "renamed", "a getter override runs");
  assert(String(renamed) === "/x/g", "`toString` reads the regex itself");
}
