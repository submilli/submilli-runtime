// expect-error: Function lacks ending return statement and return type does not include 'undefined'.
// expect-help: method `Counter.pick` does not return a value on all paths
// expect-help: getter `Counter.sign` does not return a value on all paths
// expect-error: Type '() => number | undefined' is not assignable to type '() => number'.
// expect-help: field `next` initializer is `() => number | undefined`, expected `() => number`
// expect-error-count: 3
class Counter {
  private count: number = 0;
  readonly next: () => number = () => {
    if (this.count > 0) {
      return this.count;
    }
  };

  pick(flag: boolean): number {
    if (flag) {
      return 1;
    }
  }

  get sign(): number {
    if (this.count > 0) {
      return 1;
    }
  }
}

function main(): void {
  console.log(new Counter().pick(true).toString());
}
