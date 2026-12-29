// expect-error: Property 'orign' does not exist on type 'typeof Counter'. Did you mean 'origin'?
// expect-help: class `Counter` has no static member `orign`
class Counter {
  static origin(): number {
    return 0;
  }
}

function main(): void {
  Counter.orign();
}
