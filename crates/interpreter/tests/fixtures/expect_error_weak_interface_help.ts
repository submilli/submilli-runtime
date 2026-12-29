// expect-error-count: 1
// expect-error: Type '{ b: number }' has no properties in common with type 'Weak'.
// expect-help: every field of `Weak` is optional
// expect-help: must share at least one field with such a type
interface Weak { a?: number; }
function main(): void {
    const unrelated = { b: 1 };
    const target: Weak = unrelated;
}
