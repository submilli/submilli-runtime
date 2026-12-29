// expect-error: Property 'origin' does not exist on type 'Counter'. Did you mean to access the static member 'Counter.origin' instead?
class Counter {
  static origin(): number {
    return 0;
  }
}

function main(): void {
  const c = new Counter();
  c.origin();
}
