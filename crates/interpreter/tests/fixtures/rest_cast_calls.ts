// A function cast to a rest function type is called as in JavaScript: with each
// argument by itself, whatever they are, and its errors reach the caller.
type Rest = (first: string, ...more: unknown[]) => string;

function show(first: string, second: unknown = "default"): string {
  return `${first} ${String(second)}`;
}

function fail(first: string): string {
  throw new Error(first);
}

function main(): void {
  const shown = show as unknown as Rest;
  const none: unknown[] = [];
  assert(shown("a", ...none) === "a default", "an empty spread");
  assert(shown("a", undefined) === "a default", "`undefined` takes the default");
  assert(shown("a", null) === "a null", "`null` does not");

  const values: unknown[] = ["b", "c", "d"];
  values.pop();
  values.pop();
  assert(shown("a", ...values) === "a b", "an array that was shortened");
  assert(values.length === 1, "the spread array is unchanged");
  const many: unknown[] = Array.from({ length: 5000 }, (_, i) => i);
  assert(shown("a", ...many) === "a 0", "many arguments");

  assert(shown === (show as unknown as Rest), "the cast keeps the function's identity");
  assert((shown as unknown as typeof show)("a") === "a default", "and casts back");

  const failing = fail as unknown as Rest;
  const steps: string[] = [];
  try {
    failing("thrown", 1);
  } catch (e) {
    steps.push(e.message);
  } finally {
    steps.push("finally");
  }
  assert(steps.join() === "thrown,finally", "an error reaches the caller");

  const calls: Rest[] = [];
  const recurse = (first: string): string => calls[0](first, 1);
  calls.push(recurse as unknown as Rest);
  let overflowed = false;
  try {
    calls[0]("again");
  } catch (e) {
    overflowed = e instanceof RangeError;
  }
  assert(overflowed, "endless recursion is a RangeError");
}
