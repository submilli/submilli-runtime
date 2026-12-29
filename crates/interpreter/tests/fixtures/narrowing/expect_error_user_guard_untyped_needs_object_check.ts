// expect-help: narrow `v` to an object with `typeof v === "object" && v !== null`
// expect-error: type-guard return value does not narrow parameter `v` to `Rec`
type Rec = { [k: string]: unknown };
function isRec(v: unknown): v is Rec {
  return v !== null;
}
export function main(): void {}
