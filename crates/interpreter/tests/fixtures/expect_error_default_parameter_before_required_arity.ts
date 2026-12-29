// expect-error: Expected 2 arguments, but got 0.
function f(a: number = 4, b: number): number { return a + b; }
function main(): void { f(); }
