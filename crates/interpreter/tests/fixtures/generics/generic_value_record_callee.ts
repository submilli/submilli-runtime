// A generic function value read from a `Record` takes each call's type
// arguments.
import session from "submilli:session";
function rejects(run: () => void): boolean {
  try { run(); } catch (e: TypeError) { return e.message.indexOf("does not match") >= 0; }
  return false;
}
type Load = <T>(key: string) => T | undefined;
const load = <T,>(key: string): T | undefined => session.get<T>(key);
function main(): void {
  session.set("num", 1);
  const rec: Record<string, Load> = { a: load };
  const ra = rec["a"];
  if (ra !== undefined) {
    assert(ra<number>("num") === 1, "record value");
    assert(rejects(() => { ra<string>("num"); }), "record value binds");
  }
}
