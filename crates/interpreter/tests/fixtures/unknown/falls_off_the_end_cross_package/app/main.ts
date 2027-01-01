import { Maybe, maybe } from "@test/maybe";

function main(): void {
  assert(new Maybe(0).get() === undefined);
  assert(new Maybe(2).get() === 2);
  assert(maybe(0) === undefined);
  assert(maybe(3) === 3);
}
