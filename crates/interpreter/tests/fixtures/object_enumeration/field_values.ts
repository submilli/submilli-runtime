// The values of an object's fields, and of an array's elements, at the type the
// object declares for them.

type Prices = { apple: number; pear: number };

function main(): void {
    // A present optional field holding `undefined` is listed.
    const counts: { a?: number } = {};
    counts.a = undefined;
    assert(Object.values(counts)[0] === undefined);

    const exact: Prices = { apple: 1, pear: 2 };
    assert(Object.values(exact).reduce((total, n) => total + n, 0) === 3);
    const xs: number[] = [1, 2];
    assert(Object.values(xs).length === 2);
}
