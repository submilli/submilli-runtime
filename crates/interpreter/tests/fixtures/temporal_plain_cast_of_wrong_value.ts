// A cast to a Temporal class checks the value, whatever its static type says.
function catchesTypeError(action: () => void): boolean {
  try {
    action();
    return false;
  } catch (e) {
    return e instanceof TypeError;
  }
}

function main(): void {
  const wrong = ((): unknown => ({ wrong: 1 })) as () => Temporal.PlainDate;
  assert(catchesTypeError(() => { wrong() as Temporal.PlainDate; }), "explicit plain return cast");

  const monthDayAsYearMonth = ((): unknown => Temporal.PlainMonthDay.from("01-02")) as () => Temporal.PlainYearMonth;
  assert(catchesTypeError(() => { monthDayAsYearMonth() as Temporal.PlainYearMonth; }), "MonthDay is not YearMonth");
  const yearMonthAsMonthDay = ((): unknown => Temporal.PlainYearMonth.from("2024-01")) as () => Temporal.PlainMonthDay;
  assert(catchesTypeError(() => { yearMonthAsMonthDay() as Temporal.PlainMonthDay; }), "YearMonth is not MonthDay");
}
