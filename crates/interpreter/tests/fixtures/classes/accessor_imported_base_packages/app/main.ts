import { Base } from "@test/acc";

function readImportedOptional(b: Base | null): number | undefined {
  return b?.x;
}

function readGenericYOptional<T extends Base>(b: T | null): number | undefined {
  return b?.y;
}

function writeGenericY<T extends Base>(b: T, v: number): void {
  b.y = v;
}

function main(): void {
  assert(readImportedOptional(new Base()) === 10, "optional-chain read invokes the getter");
  assert(readImportedOptional(null) === undefined, "optional-chain null short-circuits");

  const gb = new Base();
  writeGenericY(gb, 333);
  assert(gb.heldY === 333, "generic write invokes the setter");
  assert(readGenericYOptional(gb) === 333, "generic optional-chain read invokes the getter");
  assert(readGenericYOptional(null) === undefined, "generic optional-chain null short-circuits");
}
