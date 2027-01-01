import { callWithThree, isPair, packed } from "@test/rest";

const own = (first: string): string => `own ${first}`;

function main(): void {
  const f = packed();
  assert(f("a") === "a+none" && f("a", "b", "c") === "a+b", "called in the other package");
  assert(isPair(f), "the function's identity");

  const erased: unknown = f;
  assert((erased as typeof f)("a", "b") === "a+b", "cast to the same type");
  assert((erased as (a: string, b: string) => string)("a", "b") === "a+b", "cast to a fixed one");
  const longer = erased as (a: string, b: string, ...more: string[]) => string;
  assert(longer("a", "b", "c") === "a+b", "cast to another number of fixed parameters");
  assert(callWithThree(own as unknown as typeof f) === "own x", "an adapter made here, called there");
}
