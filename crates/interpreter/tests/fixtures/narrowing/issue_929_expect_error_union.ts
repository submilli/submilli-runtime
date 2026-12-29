// expect-error: Argument of type 'boolean | T' is not assignable to parameter of type 'number | T | null'.
class Box<T> {
  target(value: T | number | null): void {}
  source(value: T | boolean): void { this.target(value); }
}
export function main(): void {}
