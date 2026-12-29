// expect-error: Element implicitly has an 'any' type because expression of type '"01"' can't be used to index type '{ [key: `${bigint}`]: boolean }'.
// expect-help: field
function main(): void { const x: Record<`${bigint}`, boolean> = {}; x["01"] = true; }
