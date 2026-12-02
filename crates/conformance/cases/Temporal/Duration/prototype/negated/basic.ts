// test262: test/built-ins/Temporal/Duration/prototype/negated/basic.js
// expect-fail: Duration slots are capped well below the standard's 2^32 limit — the 1e5-years rows throw "overflows the maximum duration"

function checkDuration(
  d: Temporal.Duration,
  years: number, months: number, weeks: number, days: number,
  hours: number, minutes: number, seconds: number,
  milliseconds: number, microseconds: number, nanoseconds: number,
  message: string,
): void {
  assertSameValue(d.years, years, `${message}: years`);
  assertSameValue(d.months, months, `${message}: months`);
  assertSameValue(d.weeks, weeks, `${message}: weeks`);
  assertSameValue(d.days, days, `${message}: days`);
  assertSameValue(d.hours, hours, `${message}: hours`);
  assertSameValue(d.minutes, minutes, `${message}: minutes`);
  assertSameValue(d.seconds, seconds, `${message}: seconds`);
  assertSameValue(d.milliseconds, milliseconds, `${message}: milliseconds`);
  assertSameValue(d.microseconds, microseconds, `${message}: microseconds`);
  assertSameValue(d.nanoseconds, nanoseconds, `${message}: nanoseconds`);
}

function main(): void {
  const d1 = new Temporal.Duration();
  checkDuration(d1.negated(), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, "blank");

  const d2 = new Temporal.Duration(1, 2, 3, 4, 5, 6, 7, 8, 9, 10);
  checkDuration(d2.negated(), -1, -2, -3, -4, -5, -6, -7, -8, -9, -10, "positive values");

  const d3 = new Temporal.Duration(1e5, 2e5, 3e5, 4e5, 5e5, 6e5, 7e5, 8e5, 9e5, 10e5);
  checkDuration(d3.negated(), -1e5, -2e5, -3e5, -4e5, -5e5, -6e5, -7e5, -8e5, -9e5, -10e5, "large positive values");

  const d4 = new Temporal.Duration(-1, -2, -3, -4, -5, -6, -7, -8, -9, -10);
  checkDuration(d4.negated(), 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, "negative values");

  const d5 = new Temporal.Duration(-1e5, -2e5, -3e5, -4e5, -5e5, -6e5, -7e5, -8e5, -9e5, -10e5);
  checkDuration(d5.negated(), 1e5, 2e5, 3e5, 4e5, 5e5, 6e5, 7e5, 8e5, 9e5, 10e5, "large negative values");

  const d6 = new Temporal.Duration(1, 0, 3, 0, 5, 0, 7, 0, 9);
  checkDuration(d6.negated(), -1, 0, -3, 0, -5, 0, -7, 0, -9, 0, "some zeros with positive values");

  const d7 = new Temporal.Duration(-1, 0, -3, 0, -5, 0, -7, 0, -9);
  checkDuration(d7.negated(), 1, 0, 3, 0, 5, 0, 7, 0, 9, 0, "some zeros with negative values");

  const d8 = new Temporal.Duration(0, -2, 0, -4, 0, -6, 0, -8, 0, -10);
  checkDuration(d8.negated(), 0, 2, 0, 4, 0, 6, 0, 8, 0, 10, "other zeros with negative values");
}
