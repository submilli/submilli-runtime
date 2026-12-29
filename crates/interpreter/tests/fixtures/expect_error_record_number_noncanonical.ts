// expect-error: Element implicitly has an 'any' type because expression of type '"01"' can't be used to index type '{ [key: number]: boolean }'.
// expect-help: field
function main(): void { const value: Record<number, boolean> = {}; value["01"] = true; }
