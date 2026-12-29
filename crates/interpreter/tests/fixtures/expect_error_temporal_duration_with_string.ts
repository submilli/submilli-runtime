// expect-error: Argument of type 'string' is not assignable to parameter of type 'Temporal.DurationFields | Temporal.Duration'.
function main(): void {
  Temporal.Duration.from("PT1H").with("PT2H");
}
