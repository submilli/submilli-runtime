// SUB-2581: a script class extends a Temporal class. `super(…)` builds the
// value, inherited methods and getters read it, an override wins, and
// String/JSON/equality are the Temporal class's.

class Birthday extends Temporal.PlainDate {
  label: string;
  constructor(year: number, month: number, day: number, label: string) {
    super(year, month, day);
    this.label = label;
  }
  describe(): string {
    return `${this.label}: ${this.toString()} (${this.dayOfWeek})`;
  }
  toString(): string {
    return `<${super.toString()}>`;
  }
}

class Span extends Temporal.Duration {}

// `super(…)` with a bigint and a string.
class Moment extends Temporal.Instant {
  constructor(seconds: bigint) {
    super(seconds * 1000000000n);
  }
}

class Meeting extends Temporal.ZonedDateTime {
  title: string;
  constructor(epochNanoseconds: bigint, timeZone: string, title: string) {
    super(epochNanoseconds, timeZone);
    this.title = title;
  }
}

class Shifted extends Temporal.PlainTime {
  get hour(): number {
    return 99;
  }
}

interface HasHour {
  readonly hour: number;
}

function main(): void {
  const b = new Birthday(2000, 1, 31, "me");
  assert(b instanceof Birthday && b instanceof Temporal.PlainDate, "instanceof both");
  const u: unknown = b;
  assert(!(u instanceof Temporal.PlainDateTime), "not a PlainDateTime");
  assert(b.year === 2000 && b.month === 1 && b.day === 31, "inherited getters");
  assert(b.describe() === "me: <2000-01-31> (1)", "own method, override and getter");
  assert(String(b) === "<2000-01-31>", "String calls the override");
  assert(JSON.stringify(b) === '"2000-01-31"', "toJSON is PlainDate's");
  assert(b.toJSON() === "2000-01-31", "inherited toJSON");
  assert(b.equals("2000-01-31") && b.equals(Temporal.PlainDate.from("2000-01-31")), "equals");

  // A method of the class makes a value of the class, not the subclass.
  const next = b.add({ days: 1 });
  assert(next.toString() === "2000-02-01", "add");
  const n: unknown = next;
  assert(!(n instanceof Birthday), "add makes a PlainDate");
  const copy: unknown = Temporal.PlainDate.from(b);
  assert(copy instanceof Temporal.PlainDate && !(copy instanceof Birthday), "from copies");
  assert(Temporal.PlainDate.compare(b, "2000-02-01") === -1, "compare");

  const s = new Span(0, 0, 0, 0, 1, 30);
  assert(s.hours === 1 && s.minutes === 30 && s.toString() === "PT1H30M", "Duration subclass");
  assert(s.negated().toString() === "-PT1H30M", "inherited method");

  const m = new Moment(1n);
  assert(m.toString() === "1970-01-01T00:00:01Z" && m.epochMilliseconds === 1000, "Instant subclass");
  const meeting = new Meeting(0n, "UTC", "standup");
  assert(meeting.timeZoneId === "UTC" && meeting.hour === 0, "ZonedDateTime subclass");
  assert(Object.keys(meeting).join(",") === "title", "only the own field is a key");
  const merged = Object.assign({}, meeting);
  assert(merged.title === "standup", "Object.assign copies the own field");

  // An overridden getter wins, read directly or through a structural type;
  // the class's own methods read the value.
  const shifted = new Shifted(10, 30);
  const h: HasHour = shifted;
  assert(shifted.hour === 99 && h.hour === 99, "getter override");
  assert(shifted.toString() === "10:30:00", "toString reads the value");

  // `from` and `fromJson` of a subclass instance make a value of the class.
  const time: unknown = Temporal.PlainTime.from(shifted);
  assert(time instanceof Temporal.PlainTime && !(time instanceof Shifted), "PlainTime.from copies");
  const decoded: unknown = Temporal.PlainTime.fromJson(shifted);
  assert(!(decoded instanceof Shifted), "fromJson copies");
  const instant: unknown = Temporal.Instant.from(m);
  assert(!(instant instanceof Moment), "Instant.from copies");

  // A subclass instance is an object of its own: it compares by identity,
  // as any class instance does, never by the date it holds.
  const first = new Birthday(2024, 1, 1, "first");
  const second = new Birthday(2024, 1, 1, "second");
  const plain: Temporal.PlainDate = new Temporal.PlainDate(2024, 1, 1);
  assert(first === first && first !== second, "identity");
  assert(first !== plain && plain !== first, "a subclass instance is not its base value");
  assert(new Set<Temporal.PlainDate>([first, second, plain]).size === 3, "distinct Set members");
  assert([first, second].indexOf(second) === 1, "indexOf finds the object");
}
