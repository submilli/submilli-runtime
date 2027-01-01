// A generic function value that reaches a function type through `unknown` keeps
// no type arguments, so its run-time tests of them fail.
import session from "submilli:session";

function rejects(run: () => void): boolean {
  try {
    run();
  } catch (e: TypeError) {
    return e.message.indexOf("does not match") >= 0;
  }
  return false;
}

const load = <T,>(key: string): T | undefined => session.get<T>(key);

function main(): void {
  session.set("num", 1);
  const hidden = load as unknown as (key: string) => number | undefined;
  assert(rejects(() => { hidden("num"); }), "through `unknown`, its type arguments are poisoned");
}
