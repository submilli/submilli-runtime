// expect-error: Cannot assign to 'LIMIT' because it is a read-only property.
// expect-help: cannot assign to static readonly field `Counter.LIMIT`
class Counter {
  static readonly LIMIT: number = 10;
}

function main(): void {
  Counter.LIMIT = 20;
}
