// `console` is an object holding its `log`, and `Console` an interface, as in
// TypeScript's lib: an object literal or a class can be a `Console`, an
// interface can extend it, and a spread of `console` copies its `log`.
interface LabeledConsole extends Console {
  label: string;
}

class Recorder implements Console {
  lines: number = 0;

  log(...values: unknown[]): void {
    this.lines = this.lines + values.length;
  }
}

function report(out: Console, value: number): void {
  out.log("value", value);
}

function main(): void {
  report(console, 1);
  const recorder = new Recorder();
  report(recorder, 2);
  assert(recorder.lines === 2, "a class implementing Console");

  let logged = 0;
  const labeled: LabeledConsole = {
    label: "mine",
    log(...values: unknown[]): void {
      logged = values.length;
    },
  };
  report(labeled, 3);
  assert(logged === 2 && labeled.label === "mine", "an interface extending Console");

  const copy = { ...console };
  assert(typeof copy.log === "function", "a spread copies log");
  copy.log("from the copy");

  const held: unknown = console;
  assert(typeof held === "object" && held === console, "console is an object");
  assert(String(console) === "[object console]", "String of console");
  assert(JSON.stringify(console) === "{}", "a method has no JSON");
}
