// expect-error: Expected 1 arguments, but got 0.
// expect-help: function required(value: string | undefined): void
function required(value: string | undefined): void {}
function main(): void { required(); }
