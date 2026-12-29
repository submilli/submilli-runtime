// expect-error-count: 1
// expect-error: Expected at least 1 arguments, but got 0.
function sum(first: number, ...rest: number[]): number { return first + rest.length; }

function main(): void { sum(); }
