import type { Identity } from "@test/ident";

function copy(source: Identity): Identity {
  return { ...source };
}

function main(): void {
  const copied = copy({ id: <T,>(value: T): T => value });
  assert(copied.id<number>(1) === 1 && copied.id<string>("s") === "s");
}
