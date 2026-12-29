// expect-help: every field of `Weak` is optional
// expect-help: must share at least one field with such a type
// expect-error-count: 1
// expect-error: Type '{ b: number }' has no properties in common with type 'Weak'.
interface Weak { a?: number; }
function main(): void {
    const unrelated = { b: 1 };
    const target: Weak = unrelated;
}
