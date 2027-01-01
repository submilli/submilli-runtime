class C {
  x: number = 1;
  y: string = "s";
  private secret: number = 5;
  get(): number { return this.x; }
}
function read<K extends keyof C>(c: C, k: K): C[K] { return c[k]; }
function writeAny<K extends keyof C>(c: C, k: K, value: C[K]): void { c[k] = value; }
function main(): void {
  const c = new C();
  assert(typeof read(c, "get") === "function");
  // Writing a method key creates an own property on the receiver without affecting other instances.
  writeAny(c, "get", () => 4);
  assert(read(c, "get")() === 4 && c.get() === 4);
  assert(Object.hasOwn(c, "get") && !Object.hasOwn(new C(), "get"));
  assert(new C().get() === 1);
  assert(read(c, "x") === 1 && read(c, "y") === "s");
}
