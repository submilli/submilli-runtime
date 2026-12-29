// expect-error: Cannot assign to 'value' because it is a read-only property.
// expect-help: cannot assign to readonly field
class Box {
  readonly value: number;
  constructor(v: number) {
    this.value = v;
  }
  reset(): void {
    this.value = 0;
  }
}

function main(): void {}
