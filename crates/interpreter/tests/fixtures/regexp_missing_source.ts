// expect-error: Expected 1-2 arguments, but got 0.
// expect-help: new RegExp(source: string | RegExp, flags?: string)
function main(): void {
  new RegExp();
}
