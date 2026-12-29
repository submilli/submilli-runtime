// expect-error: Element implicitly has an 'any' type because expression of type '"n_1e999"' can't be used to index type '{ [key: `n_${number}`]: boolean }'.
// expect-help: field
function main(): void { const x: Record<`n_${number}`, boolean> = {}; x["n_1e999"] = true; }
