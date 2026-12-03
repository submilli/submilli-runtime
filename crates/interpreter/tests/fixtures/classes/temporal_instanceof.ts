// SUB-2581: the Temporal types are classes, so `instanceof` tests them and
// tells a union's members apart.

function day(x: Temporal.PlainDate | Temporal.Instant): string {
  return x instanceof Temporal.PlainDate ? `${x.year}-${x.month}` : x.toString();
}

function kind(x: unknown): string {
  if (x instanceof Temporal.Instant) return "Instant";
  if (x instanceof Temporal.ZonedDateTime) return "ZonedDateTime";
  if (x instanceof Temporal.PlainDateTime) return "PlainDateTime";
  if (x instanceof Temporal.PlainDate) return "PlainDate";
  if (x instanceof Temporal.PlainTime) return "PlainTime";
  if (x instanceof Temporal.PlainYearMonth) return "PlainYearMonth";
  if (x instanceof Temporal.PlainMonthDay) return "PlainMonthDay";
  if (x instanceof Temporal.Duration) return "Duration";
  return "other";
}

function main(): void {
  assert(day(Temporal.PlainDate.from("2024-03-09")) === "2024-3", "PlainDate arm");
  assert(day(Temporal.Instant.fromEpochMilliseconds(0)) === "1970-01-01T00:00:00Z", "Instant arm");

  assert(kind(Temporal.Instant.from("2024-03-09T00:00:00Z")) === "Instant", "Instant");
  assert(kind(Temporal.ZonedDateTime.from("2024-03-09T00:00:00+00:00[UTC]")) === "ZonedDateTime", "ZonedDateTime");
  assert(kind(Temporal.PlainDateTime.from("2024-03-09T10:00")) === "PlainDateTime", "PlainDateTime");
  assert(kind(Temporal.PlainDate.from("2024-03-09")) === "PlainDate", "PlainDate");
  assert(kind(Temporal.PlainTime.from("10:00")) === "PlainTime", "PlainTime");
  assert(kind(Temporal.PlainYearMonth.from("2024-03")) === "PlainYearMonth", "PlainYearMonth");
  assert(kind(Temporal.PlainMonthDay.from("03-09")) === "PlainMonthDay", "PlainMonthDay");
  assert(kind(Temporal.Duration.from("PT1H")) === "Duration", "Duration");
  assert(kind({ year: 2024, month: 3, day: 9 }) === "other", "a fields bag is no PlainDate");
  assert(kind("2024-03-09") === "other", "a string is no PlainDate");

  // Values a method returns are instances too.
  const date = Temporal.PlainDate.from("2024-03-09");
  assert(kind(date.toPlainDateTime()) === "PlainDateTime", "toPlainDateTime");
  const d: unknown = date.until("2024-04-01");
  assert(d instanceof Temporal.Duration, "until gives a Duration");
}
