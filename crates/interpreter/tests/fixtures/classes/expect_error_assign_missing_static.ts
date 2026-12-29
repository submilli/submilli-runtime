// expect-error: Property 'missing' does not exist on type 'typeof Counter'.
// expect-help: class `Counter` has no static member `missing`
class Counter {
  static count: number = 0;
}

function main(): void {
  Counter.missing = 1;
}
