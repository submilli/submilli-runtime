// A local typed with a type parameter holds a value that an operator gives
// from one of its parts. A part that is found is present even when it is
// `undefined`; only a part that finds no value makes the local missing.
type Box<T> = { v: T };
type N = number | undefined;

function branch<T>(xs: T[], first: boolean): T {
  const h = first ? xs[0] : xs[1];
  return h;
}

function nestedBranch<T>(xs: T[], i: number): T {
  const h = i === 0 ? xs[0] : i === 1 ? xs[1] : xs[2];
  return h;
}

function coalesced<T>(xs: T[], n: string | null): T | string {
  const h = n ?? xs[0];
  return h;
}

function either<T>(xs: T[], s: string): T | string {
  const h = s || xs[0];
  return h;
}

function both<T>(xs: T[], on: boolean): T | boolean {
  const h = on && xs[0];
  return h;
}

function stored<T>(o: Box<T>, vs: Box<T>[]): T {
  return (o.v = vs[0]?.v);
}

function switched<T>(vs: Box<T>[], d: T): string {
  const h = vs[0]?.v;
  switch (h) {
    case d:
      return "d";
    case undefined:
      return "undefined";
    default:
      return "other";
  }
}

// The value reads the local that it is assigned to.
function readsItself<T>(xs: T[], ys: T[]): T {
  let h = xs[0];
  h = ys.length === 0 ? h : ys[0];
  return h;
}

function outcome(read: () => unknown): string {
  try {
    return String(read());
  } catch (e) {
    return e.name;
  }
}

function main(): void {
  const xs: N[] = [undefined, 2];
  const missing = "MissingValueError";

  assert(outcome(() => branch<N>(xs, true)) === "undefined", "a conditional's present undefined");
  assert(outcome(() => branch<N>(xs, false)) === "2", "a conditional's present value");
  assert(outcome(() => branch<N>([1], false)) === missing, "a conditional's missing branch");
  assert(outcome(() => nestedBranch<N>(xs, 0)) === "undefined", "a nested conditional");
  assert(outcome(() => nestedBranch<N>(xs, 2)) === missing, "a nested conditional's missing branch");

  assert(outcome(() => coalesced<N>(xs, null)) === "undefined", "the right operand of `??`");
  assert(outcome(() => coalesced<N>([], null)) === missing, "the missing right operand of `??`");
  assert(outcome(() => coalesced<N>([], "s")) === "s", "the left operand of `??`");
  assert(outcome(() => either<N>(xs, "")) === "undefined", "the right operand of `||`");
  assert(outcome(() => either<N>([], "")) === missing, "the missing right operand of `||`");
  assert(outcome(() => either<N>([], "s")) === "s", "the left operand of `||`");
  assert(outcome(() => both<N>(xs, true)) === "undefined", "the right operand of `&&`");
  assert(outcome(() => both<N>([], true)) === missing, "the missing right operand of `&&`");
  assert(outcome(() => both<N>([], false)) === "false", "the left operand of `&&`");

  assert(outcome(() => stored<N>({ v: 1 }, [{ v: undefined }])) === "undefined", "an assignment's value");
  assert(outcome(() => stored<N>({ v: 1 }, [])) === missing, "an assignment's missing value");
  assert(outcome(() => switched<N>([{ v: undefined }], 5)) === "undefined", "a `switch` on a present undefined");
  assert(outcome(() => switched<N>([{ v: 5 }], 5)) === "d", "a `switch` on a present value");

  assert(outcome(() => readsItself<N>([undefined], [])) === "undefined", "a value that reads its own local");
  assert(outcome(() => readsItself<N>([], [])) === missing, "a missing value kept");
  assert(outcome(() => readsItself<N>([], [undefined])) === "undefined", "a missing value replaced");
}
