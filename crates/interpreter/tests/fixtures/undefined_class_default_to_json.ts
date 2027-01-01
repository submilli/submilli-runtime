// A class that declares no `toJson` has Submilli's default one, also read
// through optional chains.
class Empty {}
function defaultJson(value: Empty | null | undefined): string | undefined {
  return value?.toJson?.();
}
function main(): void {
  assert(new Empty().toJson?.() === "{}", "default conversion has no mutable method payload");
  assert(defaultJson(new Empty()) === "{}");
  assert(defaultJson(null) === undefined && defaultJson(undefined) === undefined);
}
