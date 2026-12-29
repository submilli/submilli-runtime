// expect-error: Property 'sound' does not exist on type 'Animal'.
// expect-error: exported function `noise` uses private type `Animal` in its signature
import { Animal } from "./animal";

// `sound` is private to module `animal`; reading it from another module is a
// "no such field" error (module-scoped privacy, docs/classes.md §2-3).
export function noise(a: Animal): string {
  return a.sound;
}
