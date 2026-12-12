// SUB-2333: `Temporal.Duration.from` and sibling DurationLike consumers
// reject field bags with no recognized defined duration field with TypeError,
// while preserving explicit zero fields.
function expectTypeError(fn: () => void, label: string): void {
  let caught = false;
  try {
    fn();
  } catch (e: Error) {
    caught = e instanceof TypeError;
  }
  assert(caught, label);
}

function main(): void {
  expectTypeError(() => {
    Temporal.Duration.from({});
  }, "Duration.from({}) throws TypeError");

  expectTypeError(() => {
    Temporal.Duration.from({ seconds: undefined });
  }, "Duration.from({ seconds: undefined }) throws TypeError");

  expectTypeError(() => {
    Temporal.Duration.from({ extra: 1 } as unknown as Temporal.DurationFields);
  }, "Duration.from with only unrecognized fields throws TypeError");

  expectTypeError(() => {
    Temporal.Duration.from("PT1S").with({});
  }, "Duration.with({}) throws TypeError");

  expectTypeError(() => {
    Temporal.Duration.from("PT1S").with({ minutes: undefined });
  }, "Duration.with({ minutes: undefined }) throws TypeError");

  expectTypeError(() => {
    Temporal.Instant.from("2024-01-01T00:00:00Z").add({});
  }, "Instant.add({}) throws TypeError");

  expectTypeError(() => {
    Temporal.PlainDate.from("2024-01-01").add({});
  }, "PlainDate.add({}) throws TypeError");

  expectTypeError(() => {
    Temporal.PlainTime.from("12:00:00").subtract({});
  }, "PlainTime.subtract({}) throws TypeError");

  expectTypeError(() => {
    Temporal.Duration.compare({}, "PT0S");
  }, "Duration.compare({}, ...) throws TypeError");

  assert(
    Temporal.Duration.from({ seconds: 0 }).toString() === "PT0S",
    "explicit { seconds: 0 } produces PT0S",
  );
  assert(
    Temporal.Duration.from({ years: 0 }).toString() === "PT0S",
    "explicit { years: 0 } produces PT0S",
  );
  assert(
    new Temporal.Duration().toString() === "PT0S",
    "zero-arg Duration constructor still produces PT0S",
  );
  assert(
    Temporal.Duration.from("PT5S").with({ seconds: 0 }).toString() === "PT0S",
    "Duration.with({ seconds: 0 }) succeeds",
  );
}
