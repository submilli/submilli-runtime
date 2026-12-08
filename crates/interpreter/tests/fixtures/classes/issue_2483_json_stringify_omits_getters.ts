// SUB-2483: `JSON.stringify` of a class instance writes only own enumerable
// data properties and skips prototype getters, matching JavaScript and key
// enumeration (`Object.keys`, spreads, `for...in`, `Object.values`).
class P {
  n: number = 1;
  private secret: number = 3;
  get dbl(): number {
    return this.n * 2;
  }
  private get hidden(): number {
    return this.secret * 10;
  }
  set sink(_v: number) {}
}

class Child extends P {
  extra: string = "ok";
  get childGetter(): number {
    return 99;
  }
}

class ExplodingGetter {
  x: number = 7;
  get boom(): number {
    throw new Error("getter must not run during JSON.stringify");
  }
}

class CustomToJson {
  n: number = 1;
  get dbl(): number {
    return this.n * 2;
  }
  toJson(): string {
    return `{"custom":${this.dbl}}`;
  }
}

function main(): void {
  const p = new P();
  assert(
    JSON.stringify(p) === '{"n":1,"secret":3}',
    `JSON.stringify skips class getters: ${JSON.stringify(p)}`,
  );
  assert(
    JSON.stringify(Object.keys(p)) === '["n","secret"]',
    "Object.keys agrees with JSON.stringify",
  );

  const child = new Child();
  assert(
    JSON.stringify(child) === '{"extra":"ok","n":1,"secret":3}',
    `subclass skips own and inherited getters: ${JSON.stringify(child)}`,
  );

  // Getter is never invoked during JSON.stringify.
  assert(
    JSON.stringify(new ExplodingGetter()) === '{"x":7}',
    "throwing getter is not invoked",
  );

  // Explicit toJson() override still controls serialization.
  assert(
    JSON.stringify(new CustomToJson()) === '{"custom":2}',
    "toJson override still works",
  );
}
