// expect-error: Element implicitly has an 'any' type because expression of type '"xx42"' can't be used to index type '{ [key: `${string}${number}`]: boolean }'.
// expect-help: field
function main(): void { const x: Record<`${string}${number}`, boolean> = {}; x["xx42"] = true; }
