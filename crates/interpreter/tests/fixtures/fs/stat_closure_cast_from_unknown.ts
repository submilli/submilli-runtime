// A closure that returns a `Stat`, cast back from `unknown`, reads the host's
// fields.
import { stat, writeText, Stat } from "submilli:fs";

function main(): void {
  writeText("/f.txt", "abc");
  const lookup = (p: string): Stat | undefined => stat(p);
  const held: unknown = lookup;
  const back = held as (p: string) => Stat | undefined;
  assert(back("/f.txt")!.size === 3, "a closure cast keeps its host-typed signature");
}
