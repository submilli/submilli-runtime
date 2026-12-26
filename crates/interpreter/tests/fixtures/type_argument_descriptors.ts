// A type argument holds types that nothing else in the program uses, so only
// the call that passes it leads to them.
interface Named<T> { name: string }
interface Growing<T> { v: T; next: Growing<T[]> | null }
interface Cleared extends Required<{ cleared?: undefined }> { kept: number }
class Box<T> {
  held: T;
  constructor(held: T) {
    this.held = held;
  }
}

class Methods {
  static make<T>(): number {
    return 3;
  }
}

function unused<T>(): number {
  return 1;
}

function count<T>(xs: T[]): number {
  return xs.length;
}

function step<T, I extends Iterator<T>>(it: I): number {
  it.next();
  return 2;
}

function main(): void {
  assert(unused<Named<{ onlyInNamed: number }>>() === 1, "an argument the interface doesn't use");
  assert(unused<[Named<{ onlyInTuple: number }>, number]>() === 1, "inside a tuple");
  assert(unused<Map<string, Named<{ onlyInMap: number }>>>() === 1, "inside a Map");
  assert(unused<Box<Named<{ onlyInBox: number }>>>() === 1, "inside a class");
  assert(Methods.make<Named<{ onlyInStatic: number }>>() === 3, "a static method");
  assert(unused<Cleared>() === 1, "an inherited property no value can have");
  assert(unused<Required<{ onlyRequired?: undefined }>>() === 1, "a property no value can have");
  assert(unused<Box<Required<{ inBox: "a"; onlyInBoxed?: undefined }>>>() === 1, "one inside a class");
  assert(unused<Required<[undefined?]>>() === 1, "a tuple element no value can have");
  assert(count<Growing<number>>([]) === 0, "an interface whose argument grows");
  assert(step("x,y".split(",").keys()) === 2, "a bound at an inferred argument");
}
