// SUB-2581: a Temporal value read through a structural type or `unknown`
// reaches its getters and methods by name.

interface HasYear {
  readonly year: number;
}

interface Printable {
  toString(): string;
}

function yearOf(x: HasYear): number {
  return x.year;
}

function main(): void {
  const date = Temporal.PlainDate.from("2024-03-09");
  assert(yearOf(date) === 2024, "a getter through an interface");
  assert(yearOf(Temporal.PlainDateTime.from("1999-12-31T23:59")) === 1999, "PlainDateTime");
  assert(yearOf({ year: 7 }) === 7, "a plain object still works");

  const p: Printable = Temporal.Duration.from("PT5M");
  assert(p.toString() === "PT5M", "a method through an interface");

  // A structural type may leave out a method's optional parameters.
  const toDateTime: { toPlainDateTime(): Temporal.PlainDateTime } = date;
  assert(toDateTime.toPlainDateTime().toString() === "2024-03-09T00:00:00", "no time argument");
  const span: { until(other: string): Temporal.Duration } = date;
  assert(span.until("2024-03-12").toString() === "P3D", "no options argument");
  assert(date.until("2024-03-12", undefined).toString() === "P3D", "an explicit undefined");

  // A method read as a function value through a function-typed property.
  const reader: { toPlainDateTime: () => Temporal.PlainDateTime } = date;
  const toDateTimeFn = reader.toPlainDateTime;
  assert(toDateTimeFn().toString() === "2024-03-09T00:00:00", "a method as a value");
  assert(toDateTimeFn.length === 0, "its length counts required parameters");

  // No own enumerable properties, as in JavaScript.
  assert(Object.keys(date).length === 0, "no own keys");
  assert(typeof date === "object", "typeof");
}
