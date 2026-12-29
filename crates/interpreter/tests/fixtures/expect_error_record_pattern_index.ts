// expect-error: Element implicitly has an 'any' type because expression of type '"other"' can't be used to index type '{ [key: `id_${string}`]: boolean }'.
// expect-help: field
function main(): void { const value: Record<`id_${string}`, boolean> = {}; value["other"] = true; }
