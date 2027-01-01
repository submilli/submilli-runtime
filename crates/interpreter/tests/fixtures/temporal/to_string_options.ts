// SUB-2952: `toString(options?)` of the Temporal types. The expected strings
// are Node.js 26's.
function is(actual: string, expected: string): void {
  assert(actual === expected, `expected ${expected}, got ${actual}`);
}

type Mode = "ceil" | "floor" | "expand" | "trunc" | "halfCeil" | "halfFloor" | "halfExpand" | "halfTrunc" | "halfEven";

function zoned(): void {
  const start = Temporal.ZonedDateTime.from("2020-01-01T00:00:00+00:00[UTC]");
  is(start.toString({ timeZoneName: "never" }), "2020-01-01T00:00:00+00:00");

  const late = Temporal.ZonedDateTime.from("2024-03-10T01:59:30.5-05:00[America/New_York]");
  is(late.toString({ smallestUnit: "second", timeZoneName: "never" }), "2024-03-10T01:59:30-05:00");
  is(
    late.toString({ smallestUnit: "second", timeZoneName: "never", calendarName: "never" }),
    "2024-03-10T01:59:30-05:00",
  );
  is(late.toString({ offset: "never" }), "2024-03-10T01:59:30.5[America/New_York]");
  is(late.toString({ offset: "never", timeZoneName: "never" }), "2024-03-10T01:59:30.5");
  is(
    late.toString({ timeZoneName: "critical", calendarName: "critical" }),
    "2024-03-10T01:59:30.5-05:00[!America/New_York][!u-ca=iso8601]",
  );
  // The exact time is rounded, so the wall clock jumps over the missing hour.
  is(late.toString({ smallestUnit: "minute", roundingMode: "ceil" }), "2024-03-10T03:00-04:00[America/New_York]");

  // An offset with seconds prints rounded to a minute.
  const monrovia = Temporal.ZonedDateTime.from("1949-12-31T23:15:30.0005-00:44:30[Africa/Monrovia]");
  is(monrovia.toString(), "1949-12-31T23:15:30.0005-00:45[Africa/Monrovia]");
  is(monrovia.toString({ smallestUnit: "millisecond" }), "1949-12-31T23:15:30.000-00:45[Africa/Monrovia]");
}

function instant(): void {
  const t = Temporal.Instant.from("2024-06-01T10:01:30.1234565Z");
  is(t.toString({ smallestUnit: "minute" }), "2024-06-01T10:01Z");
  is(t.toString({ timeZone: "America/New_York", fractionalSecondDigits: 3 }), "2024-06-01T06:01:30.123-04:00");
  is(t.toString({ timeZone: "UTC", smallestUnit: "second" }), "2024-06-01T10:01:30+00:00");
  const paris = Temporal.ZonedDateTime.from("2020-01-01T00:00+01:00[Europe/Paris]");
  is(t.toString({ timeZone: paris, smallestUnit: "minutes" }), "2024-06-01T12:01+02:00");

  // Toward zero is down before 1970 too.
  const old = Temporal.Instant.from("1969-12-31T23:59:59.999999999Z");
  is(old.toString({ smallestUnit: "second" }), "1969-12-31T23:59:59Z");
  is(old.toString({ smallestUnit: "second", roundingMode: "trunc" }), "1969-12-31T23:59:59Z");
  is(old.toString({ smallestUnit: "second", roundingMode: "expand" }), "1970-01-01T00:00:00Z");
}

function plain(): void {
  const dt = Temporal.PlainDateTime.from("2024-12-31T23:59:30.5");
  is(dt.toString({ smallestUnit: "minute" }), "2024-12-31T23:59");
  is(dt.toString({ smallestUnit: "minute", roundingMode: "ceil" }), "2025-01-01T00:00");
  is(dt.toString({ fractionalSecondDigits: 3, calendarName: "always" }), "2024-12-31T23:59:30.500[u-ca=iso8601]");

  // The day carries forward before year 1 too.
  const carry: [string, string][] = [
    ["-000001-12-31T23:59:59.9", "0000-01-01T00:00:00"],
    ["0000-02-28T23:59:59.9", "0000-02-29T00:00:00"],
    ["0000-12-31T23:59:59.9", "0001-01-01T00:00:00"],
    ["-009999-01-01T23:59:59.9", "-009999-01-02T00:00:00"],
    ["-000001-12-31T00:00:00.1", "-000001-12-31T00:00:01"],
  ];
  for (const [from, expected] of carry) {
    is(Temporal.PlainDateTime.from(from).toString({ smallestUnit: "second", roundingMode: "ceil" }), expected);
  }

  const time = Temporal.PlainTime.from("23:59:30.5");
  is(time.toString({ smallestUnit: "minute", roundingMode: "halfExpand" }), "00:00");
  is(time.toString({ fractionalSecondDigits: 0 }), "23:59:30");
  is(time.toString({ fractionalSecondDigits: 9 }), "23:59:30.500000000");
  is(time.toString({ fractionalSecondDigits: "auto" }), "23:59:30.5");
  is(time.toString({ fractionalSecondDigits: 3, smallestUnit: "minute" }), "23:59");

  is(Temporal.PlainDate.from("2024-02-29").toString({ calendarName: "always" }), "2024-02-29[u-ca=iso8601]");
  is(Temporal.PlainDate.from("2024-02-29").toString({ calendarName: "never" }), "2024-02-29");
  // The calendar gives the reference day or year a meaning, so it prints.
  is(Temporal.PlainYearMonth.from("2024-02").toString({ calendarName: "always" }), "2024-02-01[u-ca=iso8601]");
  is(Temporal.PlainYearMonth.from("2024-02").toString({ calendarName: "auto" }), "2024-02");
  is(Temporal.PlainMonthDay.from("02-29").toString({ calendarName: "critical" }), "1972-02-29[!u-ca=iso8601]");
}

// Each mode at the half before and after an even minute.
function roundingModes(): void {
  const modes: Mode[] = [
    "ceil", "floor", "expand", "trunc", "halfCeil", "halfFloor", "halfExpand", "halfTrunc", "halfEven",
  ];
  const odd = Temporal.PlainTime.from("10:01:30");
  const even = Temporal.PlainTime.from("10:02:30");
  is(
    modes.map((roundingMode) => odd.toString({ smallestUnit: "minute", roundingMode })).join(" "),
    "10:02 10:01 10:02 10:01 10:02 10:01 10:02 10:01 10:02",
  );
  is(
    modes.map((roundingMode) => even.toString({ smallestUnit: "minute", roundingMode })).join(" "),
    "10:03 10:02 10:03 10:02 10:03 10:02 10:03 10:02 10:02",
  );
  const before = Temporal.Instant.from("1969-12-31T23:59:30Z");
  is(
    modes.map((roundingMode) => before.toString({ smallestUnit: "minute", roundingMode }).slice(11, 16)).join(" "),
    "00:00 23:59 00:00 23:59 00:00 23:59 00:00 23:59 00:00",
  );
}

// Without options, and with none set, the text is the default one.
function defaults(options?: Temporal.ZonedDateTimeToStringOptions): void {
  const z = Temporal.ZonedDateTime.from("2024-03-09T15:30:45.120+05:30[+05:30]");
  const text = "2024-03-09T15:30:45.12+05:30[+05:30]";
  is(z.toString(), text);
  is(z.toString(options), text);
  is(z.toString({}), text);
  is(z.toString({ timeZoneName: undefined }), text);
  is(String(z), text);
  is(z.toJSON(), text);
  is(z.toInstant().toString({}), "2024-03-09T10:00:45.12Z");
  is(z.toPlainDateTime().toString({}), "2024-03-09T15:30:45.12");
  is(z.toPlainTime().toString({}), "15:30:45.12");
  is(z.toPlainDate().toString({}), "2024-03-09");
}

function main(): void {
  zoned();
  instant();
  plain();
  roundingModes();
  defaults();
}
