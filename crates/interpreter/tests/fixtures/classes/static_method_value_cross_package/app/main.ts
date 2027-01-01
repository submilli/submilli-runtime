import { B, C } from "@test/base";

class Local extends B {}

function callRest(f: (x: number, ...r: number[]) => string): string {
  return f(2, 0, 0);
}

function callFixed(f: (x: number, y: number, z: number) => string): string {
  return f(2, 0, 0);
}

function callOne(f: (x: number) => string): string {
  return f(2);
}

function callName(f: (name: string) => string): string {
  return f("Ann");
}

function rejects(cast: () => void): boolean {
  try {
    cast();
  } catch (e: TypeError) {
    return e.message.includes("type mismatch");
  }
  return false;
}

function main(): void {
  const p = B.f;
  assert(p(2, 0, 0) === "22", "a value of the method's own type");
  assert(p(2) === "20", "no rest arguments");
  assert(p(2, ...[1, 2, 3]) === "23", "a spread");
  assert(callRest(B.f) === "22", "where a rest function is expected");
  assert(callFixed(B.f) === "22", "where three parameters are expected");
  assert(callOne(B.f) === "20", "where one parameter is expected");
  assert(B.f(2, 0, 0) === "22", "a direct call");
  assert(B.f === p, "one function per method");

  const all = B.all;
  assert(all("a", "b") === "a-b", "only a rest parameter");
  assert(all() === "", "no arguments");

  assert(callRest(C.f) === "22", "inherited in the package");
  assert(callFixed(Local.f) === "22", "inherited in the script");

  const greet = B.greet;
  assert(greet("Ann") === "hello Ann.", "defaults through a value");
  assert(greet("Ann", "hi") === "hi Ann.", "an optional parameter");
  assert(greet("Ann", "hi", "!") === "hi Ann!", "every argument");
  assert(callName(B.greet) === "hello Ann.", "defaults behind a narrower type");

  const limited = B.limited;
  assert(limited() === "50,60,red,0", "defaults that name the package's constants");
  assert(limited(1, 2) === "1,2,red,0", "the rest of the defaults");

  const both = B.both;
  assert(both(1) === "1,7,0", "a default before a rest parameter");
  assert(both(1, 2, 3, 4) === "1,2,2", "a default and rest arguments");
  assert(callFixed(B.both) === "2,0,1", "a default before a rest parameter, fixed");

  const held: unknown = B.f;
  assert((held as (x: number, ...r: number[]) => string)(2, 0, 0) === "22", "through unknown");
  assert((held as (x: number, y: number) => string)(2, 0) === "21", "cast to fixed parameters");

  // The package reads `fixed` as a value too, so its compiled parameters are
  // `unknown`. They must still count as required.
  const fixed: unknown = B.fixed;
  assert(B.readFixed() === fixed, "the package's own read");
  assert((fixed as (x: number, y: number) => string)(1, 2) === "1,2", "fixed parameters");
  assert(rejects(() => { const f = fixed as (x: number) => string; }), "a required parameter stays required");

  const maybe = B.maybe;
  assert(maybe(1, undefined) === "1,true", "a parameter that accepts undefined");

  const pick = B.pick;
  assert(pick("a", "b", "c") === "a:2", "a generic method");

  assert(B.f.length === 1, "length stops at a rest parameter");
  assert(B.all.length === 0, "length of only a rest parameter");
  assert(B.greet.length === 1, "length stops at a default");
  assert(B.both.length === 1, "length stops at a default before a rest parameter");
}
