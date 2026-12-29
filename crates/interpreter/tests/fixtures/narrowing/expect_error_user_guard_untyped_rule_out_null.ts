// expect-help: rule out `v !== null` too
// expect-error: type-guard return value does not narrow parameter `v` to `Rec`
// `typeof v === "object"` alone leaves `object | null`.
type Rec = { [k: string]: unknown };
function isRec(v: unknown): v is Rec {
  return typeof v === "object";
}
export function main(): void {}
