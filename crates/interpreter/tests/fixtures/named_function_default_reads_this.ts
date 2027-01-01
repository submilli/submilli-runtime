// A named function expression whose unannotated default reads `this`.
function main(): void {
    const counter = {
        base: 4,
        sum: function self(this: { base: number }, n = this.base): number {
            return (n * (n + 1)) / 2;
        },
    };
    assert(counter.sum() === 10, "named function expression default reads object `this`");
    assert(counter.sum(3) === 6, "named function expression with explicit arg");
}
