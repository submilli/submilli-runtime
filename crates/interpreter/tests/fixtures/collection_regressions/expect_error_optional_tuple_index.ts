// expect-error: Tuple type '[number, string]' of length '2' has no element at index '2'.
function item(value: [number, string] | null): string | null { return value?.[2]; }
function main(): void {}
