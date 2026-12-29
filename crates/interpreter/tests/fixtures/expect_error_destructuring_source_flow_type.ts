// expect-error: Type 'null' is not assignable to type 'string'.
function main(): void {
  const source: { x: string | null } = { x: null };
  source.x = "ok";
  let { x }: { x: string | null } = source;
  x = null;
}
