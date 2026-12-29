// expect-error-count: 3

// expect-error: Duplicate identifier 'm'.
// expect-help: duplicate member `m`
// expect-error: Cannot find name 'Bogus'.
// expect-error: Type 'string' is not assignable to type 'number'.
class C { m(): void {} get m(): Bogus { const bad: number = "s"; return 1; } }
export function main(): void {}
