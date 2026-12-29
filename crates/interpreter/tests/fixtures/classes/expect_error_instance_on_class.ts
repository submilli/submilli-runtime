// expect-error: Property 'value' does not exist on type 'typeof Counter'.
// expect-help: `value` is an instance member of `Counter`, not a static
class Counter {
  value(): number {
    return 1;
  }
}

function main(): void {
  Counter.value();
}
