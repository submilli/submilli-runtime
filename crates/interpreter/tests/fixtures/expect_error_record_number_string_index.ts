// expect-error: Element implicitly has an 'any' type because expression of type 'string' can't be used to index type '{ [key: number]: boolean }'.
// expect-help: does not satisfy
function main(): void { const value: Record<number, boolean> = {}; const key: string = "no"; value[key] = true; }
