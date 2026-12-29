// expect-error: Object literal may only specify known properties, and 'other' does not exist in type '{ [key: number]: boolean }'.
// expect-help: field
function main(): void { const x: Record<number, boolean> = { other: true }; }
