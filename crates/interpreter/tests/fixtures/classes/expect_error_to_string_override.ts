// SUB-2603: what an override of a `toString(options?)` may not do.
// expect-error: class method `toString` must have signature `(): string`
// expect-help: with parameters only if a caller can omit them
// expect-error: Property 'toString' in type 'Mistyped' is not assignable to the same property in base type 'Temporal.PlainDate'
// expect-error: Property 'toString' in type 'Regained' is not assignable to the same property in base type 'Temporal.PlainDate'
// expect-error: Property 'toString' in type 'Third' is not assignable to the same property in base type 'First'
// expect-error-count: 4
class Required extends Temporal.PlainDate {
  toString(options: Temporal.PlainDateToStringOptions): string {
    return super.toString(options);
  }
}

class Mistyped extends Temporal.PlainDate {
  toString(pad?: number): string {
    return `${pad}`;
  }
}

// `Plain` leaves the options out, which a subclass can't take back as another
// type: a call through `Temporal.PlainDate` still passes the options.
class Plain extends Temporal.PlainDate {
  toString(): string {
    return "plain";
  }
}

class Regained extends Plain {
  toString(pad?: number): string {
    return `${pad}`;
  }
}

class First {
  toString(text?: string): string {
    return text ?? "first";
  }
}

class Second extends First {
  toString(): string {
    return "second";
  }
}

class Third extends Second {
  toString(count?: number): string {
    return `${count}`;
  }
}

function main(): void {}
