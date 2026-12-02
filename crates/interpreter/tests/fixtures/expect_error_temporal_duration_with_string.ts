// expect-error: expected `Temporal.DurationFields | Temporal.Duration`, got `string`
function main(): void {
  Temporal.Duration.from("PT1H").with("PT2H");
}
