import { ReadonlyLeaf } from "@test/hidden";

function main(): void {
  // ReadonlyLeaf inherits from ReadonlyMid (not imported here).
  assert(ReadonlyLeaf.n === 50);
}
