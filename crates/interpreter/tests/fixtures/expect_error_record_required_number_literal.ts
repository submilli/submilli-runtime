// expect-error: Property '2' is missing in type '{ "1": boolean }' but required in type '{ "1": boolean; "2": boolean }'.
function main(): void { const value: Record<1 | 2, boolean> = { "1": true }; }
