// SUB-2603: a subclass of a Temporal class overrides `toString(options?)` with
// or without the options. The conversions call it without them, and a call
// through the built-in's type passes them to an override that takes them.
class Span extends Temporal.Duration {
  toString(): string {
    return "span";
  }
}

class Loud extends Temporal.Duration {
  toString(options?: Temporal.DurationToStringOptions): string {
    return `<${super.toString(options)}>`;
  }
}

class Day extends Temporal.PlainDate {
  toString(options?: Temporal.PlainDateToStringOptions): string {
    return `<${super.toString(options)}>`;
  }
}

class Deep extends Day {
  toString(): string {
    return "deep" + super.toString({ calendarName: "always" });
  }
}

// A class of the script's own, with a default.
class Padded {
  toString(pad: string = "-"): string {
    return pad + "padded";
  }
}

class Twice extends Padded {
  toString(): string {
    return super.toString("2");
  }
}

// A rest parameter can be omitted too.
class Counted {
  toString(...parts: string[]): string {
    return `${parts.length}`;
  }
}

interface Printable {
  toString(): string;
}

function print<T>(value: T): string {
  return `${value}`;
}

function main(): void {
  const span = new Span(1);
  const asDuration: Temporal.Duration = span;
  assert(span.toString() === "span" && String(span) === "span" && print(span) === "span", "no options");
  assert(asDuration.toString({ smallestUnit: "second" }) === "span", "ignores the options");

  const loud: Temporal.Duration = new Loud(0, 0, 0, 0, 1, 30);
  assert(String(loud) === "<PT1H30M>" && loud.toString() === "<PT1H30M>", "omitted options");
  assert(loud.toString({ fractionalSecondDigits: 1 }) === "<PT1H30M0.0S>", "passed options");

  const day: Temporal.PlainDate = new Day(2024, 1, 2);
  assert(day.toString({ calendarName: "always" }) === "<2024-01-02[u-ca=iso8601]>", "PlainDate options");
  assert(`${day}` === "<2024-01-02>" && JSON.stringify(day) === '"2024-01-02"', "conversions");
  const printable: Printable = day;
  assert(printable.toString() === "<2024-01-02>", "through an interface");

  const deep: Day = new Deep(2024, 1, 2);
  assert(deep.toString({ calendarName: "never" }) === "deep<2024-01-02[u-ca=iso8601]>", "two levels");
  assert(print(deep) === "deep<2024-01-02[u-ca=iso8601]>", "two levels, converted");

  const padded = new Padded();
  assert(String(padded) === "-padded" && padded.toString("+") === "+padded", "own default");
  assert([padded, padded].join() === "-padded,-padded", "an array's join");
  assert(String(new Counted()) === "0" && new Counted().toString("a", "b") === "2", "rest parameter");
  const twice: Padded = new Twice();
  assert(String(twice) === "2padded" && twice.toString("+") === "2padded", "own override");
}
