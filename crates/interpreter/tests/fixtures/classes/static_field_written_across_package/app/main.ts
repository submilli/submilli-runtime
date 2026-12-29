import { Base, Settings, Unwidened } from "@test/lib";

class SubSettings extends Settings {}

function readLevel(): number {
  return Settings.level;
}

function readTitle(): string {
  return Base.t;
}

function main(): void {
  const before = readLevel();
  assert(before === 1, `expected initial level 1, got ${before}`);
  const inherited: number = SubSettings.level;
  assert(inherited === 1, `expected inherited static level 1, got ${inherited}`);
  Settings.setNamed("abc");
  assert(Settings.level === 3, `expected level 3, got ${Settings.level}`);
  assert(SubSettings.level === 3, `expected inherited level 3, got ${SubSettings.level}`);
  Settings.level = 10;
  assert(Settings.level === 10, `expected direct write 10, got ${Settings.level}`);
  const prev = Settings.level++;
  assert(prev === 10 && Settings.level === 11, `expected postfix 10 -> 11, got ${prev} -> ${Settings.level}`);

  const titleBefore = readTitle();
  assert(titleBefore === "bt", `expected initial title bt, got ${titleBefore}`);
  Base.setShown("next");
  assert(Base.t === "next", `expected title next, got ${Base.t}`);
  Base.t = "done";
  assert(Base.t === "done", `expected direct write done, got ${Base.t}`);

  // Consumer writing a widened expression (`xs[0]`) to an unwidened imported
  // static field must coerce to the imported global's Wasm type rather than
  // widening the imported global locally.
  const xs: number[] = [42];
  Unwidened.count = xs[0];
  assert(Unwidened.count === 42, `expected unwidened count 42, got ${Unwidened.count}`);
}
