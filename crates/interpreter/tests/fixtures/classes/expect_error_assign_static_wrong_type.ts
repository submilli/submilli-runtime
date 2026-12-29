// expect-error: Type 'string' is not assignable to type 'number'.
class Counter {
  static count: number = 0;
}

function main(): void {
  Counter.count = "x";
}
