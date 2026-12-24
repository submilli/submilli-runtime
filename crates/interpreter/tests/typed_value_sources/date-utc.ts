interface DateFields {
  (value: string): unknown;
  UTC?: (year: number, monthIndex?: number) => number;
}

let calls: string[] = [];

function traced(name: string, value: number): number {
  calls.push(name);
  return value;
}

function main(): string {
  const out: string[] = [];
  const add = (...values: number[]): void => {
    out.push(values.join());
  };

  // Ordinary dates, with and without the optional fields.
  add(Date.UTC(2024, 0, 15, 12, 30), Date.UTC(2024, 1, 29, 23, 59, 59, 999));
  add(Date.UTC(2024), Date.UTC(2024, 6), Date.UTC(1970, 0, 1), Date.UTC(1969, 11, 31));

  // Two-digit years.
  add(Date.UTC(0), Date.UTC(99), Date.UTC(99.9), Date.UTC(-0.5));
  add(Date.UTC(100), Date.UTC(-1));

  // Fields outside their usual range carry over, and fractions are dropped.
  add(Date.UTC(2024, 12, 1), Date.UTC(2024, -1, 31), Date.UTC(2024, 0, 0));
  add(Date.UTC(2023, 1, 29), Date.UTC(2024, 0, 1, -1, 90, -30, 1500));
  add(Date.UTC(2024.9, 1.9, 1.9, 1.9, 1.9, 1.9, 1.9));

  // The ends of the range, and a large field that another one brings back.
  add(Date.UTC(275760, 8, 13), Date.UTC(275760, 8, 13, 0, 0, 0, 1));
  add(Date.UTC(-271821, 3, 20), Date.UTC(-271821, 3, 19, 23, 59, 59, 999));
  add(Date.UTC(1970, 0, 1e9, -24 * (1e9 - 1)), Date.UTC(300000, 0, -109000000));
  add(Date.UTC(1e300), Date.UTC(1970, 1e300), Date.UTC(1970, 0, 1e308));
  add(Date.UTC(1e6, 0, -364e6), Date.UTC(1e6 + 1, 0, -364.5e6));
  add(Date.UTC(1970, 1e7, -304e6), Date.UTC(1970, 1e7 + 1, -304e6));
  add(1 / Date.UTC(1970, 0, 1, 0, 0, 0, -0));

  // `undefined` is not an omitted field: it converts to `NaN`.
  const missing: number | undefined = calls.length === 0 ? undefined : 1;
  add(Date.UTC(NaN), Date.UTC(2024, NaN), Date.UTC(2024, 0, 1, 0, 0, 0, Infinity));
  add(Date.UTC(2024, undefined), Date.UTC(2024, 0, missing));

  // The fields evaluate once each, in order.
  add(Date.UTC(traced("year", 2024), traced("month", 0), traced("date", 2)));
  out.push(calls.join());

  // `Date` read as a value.
  const date: unknown = Date;
  out.push(typeof date + ":" + String(date) + ":" + (date === Date));
  const fields: DateFields = Date;
  const method = fields.UTC!;
  add(method.length, method(2024, 1), method(2024, undefined));
  return out.join("|");
}
