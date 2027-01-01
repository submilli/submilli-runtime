// SUB-2952: `timeZoneName` is an option of `ZonedDateTime` only.
// expect-error: 'timeZoneName' does not exist in type
// expect-error-count: 1
function main(): void {
  const now = Temporal.Instant.from("2020-01-01T00:00:00Z");
  now.toString({ timeZoneName: "never" });
}
