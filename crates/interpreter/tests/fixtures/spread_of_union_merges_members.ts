// A spread of a union of object types is one object type, where a field that
// only some members have is optional. TypeScript keeps the spread a union, so
// it rejects reading `copied.y`.
function pick(b: boolean): { x: number } | { x: string; y: boolean } {
  return b ? { x: 1 } : { x: "s", y: true };
}

function main(): void {
  const copied = { ...pick(true) };
  assert((copied.y ?? "absent") === "absent", "a field this member lacks is absent");
  const other = { ...pick(false) };
  assert(other.y === true, "a field this member has is copied");
}
