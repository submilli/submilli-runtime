// expect-error: Argument of type 'number' is not assignable to parameter of type 'string | Temporal.DurationFields | Temporal.Duration'.
function main(): void {
  const d = Temporal.Duration.from({ hours: 1 });
  d.add(5);
}
