// expect-error: An expression of type 'void' cannot be tested for truthiness.
function nothing(): void {}
function main(): void { if (nothing()) {} }
