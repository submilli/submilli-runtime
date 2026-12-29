// expect-error: Unreachable code detected.
// expect-error: Type '() => number | undefined' is not assignable to type '() => number'.
// expect-help: field `peek` initializer is `() => number | undefined`, expected `() => number`
// expect-error: Fallthrough case in switch.
// expect-help: no fallthrough
// expect-error-count: 4
class Machine {
  private state: number = 0;
  readonly peek: () => number = () => {
    if (this.state > 0) {
      return this.state;
    }
  };

  constructor() {
    return;
    this.state = 1;
  }

  set level(value: number) {
    throw new Error("read-only");
    this.state = value;
  }

  route(code: number): void {
    const handle = (): void => {
      switch (code) {
        case 1:
          this.state = 1;
        case 2:
          break;
      }
    };
    handle();
  }
}
