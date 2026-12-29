// expect-error-count: 2

// expect-error: Duplicate identifier 'm'.
// expect-help: duplicate member `m`
// expect-error: Type 'string' is not assignable to type 'number'.
class C { m(): void {} set m(x: void[]) { const bad: number = "s"; } }
export function main(): void {}
