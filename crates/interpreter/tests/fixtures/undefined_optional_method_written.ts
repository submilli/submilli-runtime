// An optional method stays writable: an interface's on an instance of a class
// that implements it with an ordinary method, and a class's own.
interface Reader {
  read?(): number;
}

class Box implements Reader {
  read(): number {
    return 8;
  }
}

class Holder {
  run?(value: number): number;
}

function main(): void {
  const mutable: Reader = new Box();
  mutable.read = (): number => 9;
  assert(mutable.read?.() === 9, "the written function is called");
  const holder = new Holder();
  assert(holder.run?.(1) === undefined, "an unset method is absent");
  holder.run = (value: number): number => value * 2;
  assert(holder.run?.(3) === 6, "a class's own optional method");
}
