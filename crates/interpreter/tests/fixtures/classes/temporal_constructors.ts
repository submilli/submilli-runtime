// SUB-2581: each Temporal class has JavaScript's positional constructor, in
// the ISO calendar. A component outside its range is a RangeError, never
// constrained.

function throwsRange(f: () => void): boolean {
  try {
    f();
  } catch (e) {
    return e instanceof RangeError;
  }
  return false;
}

function rangeMessage(f: () => void): string {
  try {
    f();
  } catch (e) {
    if (e instanceof RangeError) return e.message;
  }
  return "";
}

function main(): void {
  assert(new Temporal.PlainDate(2024, 2, 29).toString() === "2024-02-29", "PlainDate");
  assert(new Temporal.PlainTime().toString() === "00:00:00", "PlainTime defaults to midnight");
  assert(new Temporal.PlainTime(13, 5, 9, 1, 2, 3).toString() === "13:05:09.001002003", "PlainTime");
  assert(
    new Temporal.PlainDateTime(2024, 1, 2, 3, 4).toString() === "2024-01-02T03:04:00",
    "PlainDateTime",
  );
  assert(new Temporal.PlainYearMonth(2024, 5).toString() === "2024-05", "PlainYearMonth");
  assert(new Temporal.PlainMonthDay(2, 29).toString() === "02-29", "PlainMonthDay takes Feb 29");
  assert(new Temporal.Duration().toString() === "PT0S", "Duration defaults to zero");
  assert(new Temporal.Duration(0, 0, 0, 1, 2).toString() === "P1DT2H", "Duration");
  assert(new Temporal.Instant(1000000000n).toString() === "1970-01-01T00:00:01Z", "Instant");
  assert(
    new Temporal.ZonedDateTime(0n, "UTC").toString() === "1970-01-01T00:00:00+00:00[UTC]",
    "ZonedDateTime",
  );
  // Fractions are dropped, as JavaScript's ToIntegerWithTruncation does.
  assert(new Temporal.PlainDate(2024.9, 1.5, 1.2).toString() === "2024-01-01", "truncated");

  assert(throwsRange(() => new Temporal.PlainDate(2023, 2, 29)), "no Feb 29 in 2023");
  assert(throwsRange(() => new Temporal.PlainDate(2024, 13, 1)), "month 13");
  assert(throwsRange(() => new Temporal.PlainDate(NaN, 1, 1)), "NaN year");
  assert(throwsRange(() => new Temporal.PlainTime(24)), "hour 24");
  assert(throwsRange(() => new Temporal.PlainTime(0, 0, 0, 1000)), "millisecond 1000");
  assert(throwsRange(() => new Temporal.Duration(1.5)), "a fractional component");
  assert(throwsRange(() => new Temporal.Duration(1, -1)), "mixed signs");
  assert(throwsRange(() => new Temporal.PlainMonthDay(2, 30)), "Feb 30");
  assert(throwsRange(() => new Temporal.PlainDate(1e300, 1, 1)), "a year past every range");
  assert(throwsRange(() => new Temporal.PlainDate(2 ** 63, 1, 1)), "a year at the i64 bound");
  assert(rangeMessage(() => new Temporal.PlainDate(1e21, 1, 1)).includes("got 1e+21"), "JS number text");
  assert(rangeMessage(() => new Temporal.PlainDate(2023, 2, 29)).includes("2023-02-29 is not a valid date"), "an invalid day");
  assert(throwsRange(() => new Temporal.Duration(0, 0, 0, 0, 0, 0, 0, 0, 0, 2 ** 63)), "nanoseconds at the i64 bound");

  // Durations compare by value (Submilli's `===`), Duration fields of both widths included.
  const hour = new Temporal.Duration(0, 0, 0, 0, 1);
  assert(hour === Temporal.Duration.from("PT1H") && hour !== Temporal.Duration.from("PT2H"), "Duration equality");
  assert(new Set<Temporal.Duration>([hour, Temporal.Duration.from("PT1H")]).size === 1, "a Duration as a Set member");

  // A Duration component is exact within the runtime's range (nanoseconds up
  // to `i64`), and past it a RangeError, never a different duration.
  assert(
    new Temporal.Duration(0, 0, 0, 0, 0, 0, 0, 0, 0, 9e18).toString() === "PT9000000000S",
    "large nanoseconds",
  );
  assert(throwsRange(() => new Temporal.Duration(0, 0, 0, 0, 0, 0, 0, 0, 0, 1e300)), "huge nanoseconds");
  assert(throwsRange(() => new Temporal.Duration(Infinity)), "an infinite component");

  assert(throwsRange(() => new Temporal.Instant(10n ** 30n)), "an instant past the range");
  assert(throwsRange(() => new Temporal.ZonedDateTime(10n ** 30n, "UTC")), "a zoned value past the range");
  assert(throwsRange(() => new Temporal.ZonedDateTime(0n, "Mars/Olympus")), "an unknown time zone");
}
