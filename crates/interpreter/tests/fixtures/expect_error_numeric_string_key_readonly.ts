// expect-error: Index signature in type 'readonly number[]' only permits reading.
function main(): void { const xs: readonly number[] = [1]; xs["0"] = 2; }
