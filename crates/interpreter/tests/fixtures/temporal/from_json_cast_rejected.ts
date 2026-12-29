// expect-error: `as` to `Temporal.Instant` is not yet supported: class types aren't yet supported as `as` targets
function main(): void {
  const instant = JSON.parse('"2026-10-15T06:00:00Z"') as Temporal.Instant;
  console.log(instant.toString());
}
