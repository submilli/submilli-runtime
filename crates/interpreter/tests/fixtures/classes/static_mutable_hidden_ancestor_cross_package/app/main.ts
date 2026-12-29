import { BarrelSub, sentinel } from "@test/a_barrel";
import {
  PublicLeaf,
  ReadonlyLeaf,
  SubOnly,
  readMid,
  readRoot,
  setRoot,
} from "@test/hidden";

class LocalSubOnly extends SubOnly {}
class LocalBarrelSub extends BarrelSub {}
class LocalLeaf extends PublicLeaf {}

// Reads a value as a plain `number`. In TypeScript, `assert(x === 1)` narrows `x`
// to `1`, so a later `assert(x === 2)` would not compile.
function current(value: number): number {
  return value;
}

function main(): void {
  assert(sentinel === 1);
  // SubOnly and 3-package BarrelSub imported without importing Root directly.
  assert(current(SubOnly.n) === 1);
  assert(current(BarrelSub.n) === 1);
  assert(current(LocalSubOnly.n) === 1);
  assert(current(LocalBarrelSub.n) === 1);
  setRoot(3);
  assert(SubOnly.n === 3);
  assert(current(BarrelSub.n) === 3);
  assert(current(LocalSubOnly.n) === 3);
  assert(current(LocalBarrelSub.n) === 3);
  SubOnly.n = 99;
  assert(SubOnly.n === 99);
  assert(BarrelSub.n === 99);
  assert(LocalSubOnly.n === 99);
  assert(current(LocalBarrelSub.n) === 99);
  assert(readRoot() === 3);
  BarrelSub.n = 150;
  assert(BarrelSub.n === 150);
  assert(LocalBarrelSub.n === 150);
  assert(SubOnly.n === 99);
  assert(readRoot() === 3);
  LocalSubOnly.n += 1;
  assert(LocalSubOnly.n === 100);
  assert(SubOnly.n === 99);
  assert(readRoot() === 3);

  // PublicLeaf inherits from ShadowMid (not imported here), which shadows Root.n.
  assert(PublicLeaf.n === 20);
  assert(current(LocalLeaf.n) === 20);
  PublicLeaf.n = 25;
  assert(PublicLeaf.n === 25);
  assert(LocalLeaf.n === 25);
  assert(readMid() === 20);
  assert(readRoot() === 3);
  const prev: number = LocalLeaf.n++;
  assert(prev === 25);
  assert(LocalLeaf.n === 26);
  assert(PublicLeaf.n === 25);
  assert(readMid() === 20);

  // ReadonlyLeaf inherits from ReadonlyMid (not imported here).
  assert(ReadonlyLeaf.n === 50);
}
