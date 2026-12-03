// Private names, as TypeScript and JavaScript run them. The engine front end
// takes no `#` name, so `typed_value_codegen.rs` compiles this with each
// `#name` spelled `pn_name` and then gives the tree the private names back.

class A {
  #m(): number {
    return 1;
  }
  #x: number = 10;
  t(): number {
    return this.#m() * 100 + this.#x;
  }
  readA(other: A): number {
    return other.#x;
  }
}

class B extends A {
  #m(): number {
    return 2;
  }
  #x: number = 20;
  u(): number {
    return this.#m() * 100 + this.#x;
  }
}

class Counter {
  #count: number = 0;
  "#count": number = 7;
  label: string = "c";
  get #doubled(): number {
    return this.#count * 2;
  }
  set #doubled(value: number) {
    this.#count = value / 2;
  }
  bump(): number {
    this.#count++;
    this.#count += 10;
    const before = this.#count++;
    return before;
  }
  read(): number {
    return this.#count;
  }
  setDoubled(value: number): number {
    this.#doubled = value;
    return this.#doubled;
  }
  maybe(other: Counter | undefined): number {
    return other === undefined ? -1 : other.#count;
  }
  #id<T>(value: T): T {
    return value;
  }
  echo(): string {
    return this.#id<string>("e") + String(this.#id<number>(3));
  }
}

class Holder {
  #start: number;
  #fn: () => number = () => this.#start + 1;
  constructor(start: number) {
    this.#start = start;
  }
  #m(): number {
    return 4;
  }
  call(): number {
    const bound = (): number => this.#m();
    return this.#fn() * 10 + bound();
  }
}

class Shadow extends A {
  "#x": number = 5;
}

class Lexical {
  #y: number = 1;
  #n(): number {
    return 10;
  }
  get #g(): number {
    return 100;
  }
  read(other: Redeclares): number {
    return other.#y + other.#n() + other.#g;
  }
  write(other: Redeclares): void {
    other.#y = 5;
  }
  own(): number {
    return this.#y;
  }
}

class Redeclares extends Lexical {
  #y: number = 2;
  #n(): number {
    return 20;
  }
  get #g(): number {
    return 200;
  }
  mine(): number {
    return this.#y + this.#n() + this.#g;
  }
}

class Calls {
  bias: number;
  constructor(bias: number) {
    this.bias = bias;
  }
  #opt(n?: number): number {
    return (n ?? 9) + this.bias;
  }
  #def(n: number = 2): number {
    return n + this.bias;
  }
  #rest(...xs: number[]): number {
    return xs.length + this.bias;
  }
  #same<T>(value: T): T {
    return value;
  }
  #tagged<T>(value: T, n?: number): string {
    return String(value) + String((n ?? 5) + this.bias);
  }
  #taggedRest<T>(value: T, ...xs: number[]): string {
    return String(value) + String(xs.length + this.bias);
  }
  on(other: Calls): string {
    const xs = [1, 2, 3];
    return [
      other.#opt(),
      other.#opt(1),
      other.#def(),
      other.#rest(1, 2),
      other.#rest(...xs),
      other.#same<number>(4),
      other.#tagged<string>("a"),
      other.#taggedRest<string>("b", ...xs),
      this.#opt(),
      this.#def(),
      this.#rest(...xs),
      this.#tagged<boolean>(true),
    ].join(",");
  }
}

function keys(value: object): string {
  const names: string[] = [];
  for (const key in value) {
    names.push(key);
  }
  return names.join(",");
}

function lexical(): string {
  const r = new Redeclares();
  const before = r.read(r);
  r.write(r);
  return [before, r.own(), r.mine()].join(",");
}

function main(): string {
  const b = new B();
  const c = new Counter();
  const bumped = c.bump();
  const asObject: object = c;
  const spread = { ...asObject };
  const assigned = Object.assign({}, c);
  return [
    String(b.t()),
    String(b.u()),
    String(new A().readA(b)),
    String(bumped),
    String(c.read()),
    String(c.setDoubled(50)),
    String(c.read()),
    String(c.maybe(c)),
    String(c.maybe(undefined)),
    c.echo(),
    Object.keys(c).join(","),
    Object.entries(c).map((entry) => entry[0] + "=" + String(entry[1])).join(","),
    keys(c),
    JSON.stringify(c),
    JSON.stringify(spread),
    JSON.stringify(assigned),
    String("#count" in c),
    String(c["#count"]),
    keys(b),
    JSON.stringify(b),
    String(new Holder(2).call()),
    keys(new Holder(2)),
    String(new Shadow().t()),
    JSON.stringify(new Shadow()),
    lexical(),
    new Calls(0).on(new Calls(100)),
  ].join("|");
}

console.log(main());
