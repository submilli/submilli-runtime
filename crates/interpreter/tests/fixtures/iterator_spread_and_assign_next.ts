// SUB-2280: a built-in iterator has no own enumerable keys, and its `next` is
// reached through a spread copy. `Object.assign` can give it an own `next`.
function main(): void {
    const values = [1].values();
    const copy = { ...values };
    assert(JSON.stringify(copy) === "{}", "spread json");
    assert(JSON.stringify(Object.keys(copy)) === "[]", "spread lists nothing");
    const copied = copy.next();
    assert(copied.done === false && copied.value === 1, "spread keeps next");
    const assigned = Object.assign(values, { next: 1 });
    assert(assigned.next === 1, "assign writes next");
    assert(JSON.stringify(Object.keys(assigned)) === "[\"next\"]", "assign makes next own");
    const again = { ...assigned };
    assert(again.next === 1, "spread of an assigned next");
}
