// Gives `value` at the type of `like`, whatever it holds.
function untyped<T>(value: unknown, like: T): T {
  const held: { value: T } = { value: like };
  (held as { value: unknown }).value = value;
  return held.value;
}

function main(): void {
  const makeDate = (): Temporal.PlainDate => Temporal.PlainDate.from("2024-01-02");
  const makeTime = (): Temporal.PlainTime => Temporal.PlainTime.from("03:04:05");
  const makeDateTime = (): Temporal.PlainDateTime =>
    Temporal.PlainDateTime.from("2024-01-02T03:04:05");
  const makeYearMonth = (): Temporal.PlainYearMonth => Temporal.PlainYearMonth.from("2024-01");
  const makeMonthDay = (): Temporal.PlainMonthDay => Temporal.PlainMonthDay.from("01-02");

  assert(makeDate().day === 2, "PlainDate erased return");
  assert(makeTime().hour === 3, "PlainTime erased return");
  assert(makeDateTime().second === 5, "PlainDateTime erased return");
  assert(makeYearMonth().month === 1, "PlainYearMonth erased return");
  assert(makeMonthDay().day === 2, "PlainMonthDay erased return");

  const acceptsNullable = (value: Temporal.PlainDate | null): number =>
    value === null ? 0 : value.day;
  assert(acceptsNullable(makeDate()) === 2, "nullable plain interface parameter");
  assert(acceptsNullable(null) === 0, "nullable plain interface null parameter");

  const wrong = (): Temporal.PlainDate => untyped({ wrong: 1 }, makeDate());
  const actual: unknown = wrong();
  assert(JSON.stringify(actual) === '{"wrong":1}', "return annotations preserve actual values");
  assert(!(actual instanceof Temporal.PlainDate), "an annotation makes no PlainDate");

  const monthDay: unknown = makeMonthDay();
  assert(!(monthDay instanceof Temporal.PlainYearMonth), "MonthDay is not YearMonth");
  const yearMonth: unknown = makeYearMonth();
  assert(!(yearMonth instanceof Temporal.PlainMonthDay), "YearMonth is not MonthDay");
}
