// expect-error: Element implicitly has an 'any' type because expression of type '"1"' can't be used to index type '{ [key: `${number}`]: boolean }'.
// expect-help: field
function main(): void { const x: Record<`${number}`, boolean> = {}; x[1] = true; }
