// SUB-2484: TypeScript `private` is a compile-time visibility check only;
// `in` and `JSON.stringify` see `private` own data fields just like key
// enumeration, spreads, and `Object.hasOwn`.
class P {
  private secret: number = 1;
  pub: number = 2;
  private optAbsent?: number;
  private optPresent?: number = 4;
  private helper(): number {
    return this.secret;
  }
  private get computed(): number {
    return this.secret + 10;
  }
  read(): number {
    return this.helper() + this.computed + (this.optPresent ?? 0);
  }
}

class ParamProp {
  constructor(private secret: number, public shown: string) {}
  read(): number {
    return this.secret;
  }
}

class Child extends P {
  private childSecret: string = "c";
  readChild(): string {
    return this.childSecret;
  }
}

class SetterOnly {
  private last: number = 0;
  private set sink(v: number) {
    this.last = v;
  }
  feed(v: number): number {
    this.sink = v;
    return this.last;
  }
}

class PrivateCause {
  private cause: string = "root";
  peek(): string {
    return this.cause;
  }
}

function main(): void {
  const p = new P();
  assert("secret" in p, "private field visible to `in`");
  assert("pub" in p, "public field visible to `in`");
  assert("optAbsent" in p, "declared optional private field is an own property");
  assert(Object.hasOwn(p, "optAbsent"), "Object.hasOwn sees declared optional private field");
  assert(Object.keys(p).includes("optAbsent"), "Object.keys sees declared optional private field");
  assert("optPresent" in p, "present optional private field visible to `in`");
  assert("helper" in p, "private method visible to `in`");
  assert("computed" in p, "private getter visible to `in`");
  assert(
    JSON.stringify(p) === '{"optPresent":4,"pub":2,"secret":1}',
    `JSON.stringify includes private data fields: ${JSON.stringify(p)}`,
  );
  assert(Object.hasOwn(p, "secret"), "Object.hasOwn sees private field");
  assert(Object.keys(p).includes("secret"), "Object.keys sees private field");
  const asObj: { pub: number } = p;
  const spreadCopy = { ...asObj };
  assert(
    JSON.stringify(spreadCopy) === '{"optPresent":4,"pub":2,"secret":1}',
    "spread copies private fields",
  );
  const assignCopy = Object.assign({}, p);
  assert(
    JSON.stringify(assignCopy) === '{"optPresent":4,"pub":2,"secret":1}',
    `Object.assign copies private data fields: ${JSON.stringify(assignCopy)}`,
  );
  assert(p.read() === 16, "private members still work inside class");

  const pp = new ParamProp(9, "ok");
  assert("secret" in pp, "private parameter property visible to `in`");
  assert(
    JSON.stringify(pp) === '{"secret":9,"shown":"ok"}',
    `JSON.stringify parameter property: ${JSON.stringify(pp)}`,
  );
  assert(pp.read() === 9, "parameter property value intact");

  const child = new Child();
  assert("secret" in child, "inherited private field visible to `in`");
  assert("childSecret" in child, "own subclass private field visible to `in`");
  assert(
    JSON.stringify(child) === '{"childSecret":"c","optPresent":4,"pub":2,"secret":1}',
    `JSON.stringify subclass with private fields: ${JSON.stringify(child)}`,
  );
  assert(child.readChild() === "c", "subclass private field intact");

  // Object.assign into a class instance updates its existing private slot in place
  // without appending a duplicate key.
  const targetA = new ParamProp(1, "a");
  const sourceB = new ParamProp(2, "b");
  Object.assign(targetA, sourceB);
  assert(targetA.read() === 2, "Object.assign updates private field in place");
  assert(
    JSON.stringify(targetA) === '{"secret":2,"shown":"b"}',
    `Object.assign produces no duplicate JSON keys: ${JSON.stringify(targetA)}`,
  );
  assert(
    Object.keys(targetA).length === 2,
    `Object.keys has no duplicate private key: ${Object.keys(targetA).join(",")}`,
  );
  Object.assign(targetA, { secret: 99 });
  assert(targetA.read() === 99, "Object.assign from plain object updates private field");
  assert(
    JSON.stringify(targetA) === '{"secret":99,"shown":"b"}',
    `Object.assign plain object keeps single JSON key: ${JSON.stringify(targetA)}`,
  );

  // Setter-only private accessor: visible to `in`, omitted from `JSON.stringify`.
  const setterOnly = new SetterOnly();
  assert("sink" in setterOnly, "private setter visible to `in`");
  assert(
    JSON.stringify(setterOnly) === '{"last":0}',
    `private setter omitted from JSON.stringify: ${JSON.stringify(setterOnly)}`,
  );
  assert(setterOnly.feed(7) === 7, "private setter still works");

  // Error options with a private `cause` field preserve `cause` consistently
  // with `in`.
  const opts = new PrivateCause();
  assert("cause" in opts, "private cause visible to `in`");
  const err = new Error("boom", opts as unknown as { cause?: unknown });
  assert(err.cause === "root", `Error reads private cause option: ${String(err.cause)}`);
}
