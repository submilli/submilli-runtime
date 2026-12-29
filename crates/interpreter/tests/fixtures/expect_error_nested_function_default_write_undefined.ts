// expect-error: Type 'undefined' is not assignable to type 'number'.
function main(): number {
    function defaulted(value = 2): number {
        value = undefined;
        return value;
    }
    return defaulted();
}
