// SUB-2952: the option types list the valid values, but a write through a
// wider type can still store another one. `toString` refuses it.
interface Loose {
  calendarName?: unknown;
  fractionalSecondDigits?: unknown;
  roundingMode?: unknown;
  smallestUnit?: unknown;
  timeZoneName?: unknown;
}

function refused(write: (options: Loose) => void): string {
  const options: Temporal.ZonedDateTimeToStringOptions = {};
  write(options);
  try {
    return Temporal.ZonedDateTime.from("2020-01-01T00:00:00+00:00[UTC]").toString(options);
  } catch (e) {
    return e instanceof RangeError ? e.message : "not a RangeError";
  }
}

function main(): void {
  const label = "Temporal.ZonedDateTime.toString: ";
  const unit = refused((o) => { o.smallestUnit = "hours"; });
  assert(
    unit === label + 'unknown smallestUnit "hours"; use one of minute, second, millisecond, microsecond, nanosecond',
    unit,
  );
  const name = refused((o) => { o.timeZoneName = "always"; });
  assert(name === label + 'unknown timeZoneName "always"; use one of auto, never, critical', name);
  const calendar = refused((o) => { o.calendarName = null; });
  assert(calendar === label + "calendarName must be a string", calendar);
  const mode = refused((o) => { o.roundingMode = "up"; });
  assert(mode.startsWith(label + 'unknown roundingMode "up"'), mode);

  const digits = label + 'fractionalSecondDigits must be "auto" or an integer from 0 through 9';
  for (const bad of [10, -1, -0.5, NaN, Infinity, "3", true]) {
    const message = refused((o) => { o.fractionalSecondDigits = bad; });
    assert(message === digits, `${bad}: ${message}`);
  }
  // `smallestUnit` wins, but the digits are still checked.
  const both = refused((o) => { o.fractionalSecondDigits = 10; o.smallestUnit = "minute"; });
  assert(both === digits, both);

  // An option only another type declares is an unknown property.
  const zoned: { smallestUnit: "minute"; timeZoneName: string } = { smallestUnit: "minute", timeZoneName: "bogus" };
  const t = Temporal.Instant.from("2020-01-01T00:00:00Z");
  assert(t.toString(zoned) === "2020-01-01T00:00Z", "Instant has no timeZoneName");

  let zone = "";
  try {
    t.toString({ timeZone: "Nope/Zone" });
  } catch (e) {
    zone = e instanceof RangeError ? e.message : "not a RangeError";
  }
  assert(zone.startsWith('Temporal.Instant.toString: time zone "Nope/Zone" not found'), zone);

  const zones: unknown[] = [3, true, null, {}, [1], t];
  for (const bad of zones) {
    const options: Temporal.InstantToStringOptions = {};
    const loose: { timeZone?: unknown } = options;
    loose.timeZone = bad;
    let message = "";
    try {
      t.toString(options);
    } catch (e) {
      message = e instanceof TypeError ? e.message : "not a TypeError";
    }
    assert(
      message === "Temporal.Instant.toString: the time zone must be a string or a Temporal.ZonedDateTime",
      message,
    );
  }
}
