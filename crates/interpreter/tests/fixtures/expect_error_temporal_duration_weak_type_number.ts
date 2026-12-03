// expect-error: expected `string | Temporal.DurationFields | Temporal.Duration`, got `number`
function main(): void {
  const d = Temporal.Duration.from({ hours: 1 });
  d.add(5);
}
