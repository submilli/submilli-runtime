class C {
  x: number = 1;
  y: string = "s";
  private secret: number = 5;
}
function read<K extends keyof C>(c: C, k: K): C[K] { return c[k]; }
function write<K extends "x" | "y">(c: C, k: K, v: C[K]): void { c[k] = v; }
function writeAny<K extends keyof C>(c: C, k: K, value: C[K]): void { c[k] = value; }
function maybe<K extends "x" | "y">(c: C | undefined, k: K): C[K] | undefined { return c?.[k]; }
function main(): void {
  const c = new C();
  assert(read(c, "x") === 1 && read(c, "y") === "s");
  write(c, "x", 7);
  write(c, "y", "ok");
  assert(read(c, "x") === 7 && read(c, "y") === "ok");
  writeAny(c, "x", 8);
  assert(read(c, "x") === 8);
  assert(maybe(c, "x") === 8 && maybe(undefined, "y") === undefined);
}
