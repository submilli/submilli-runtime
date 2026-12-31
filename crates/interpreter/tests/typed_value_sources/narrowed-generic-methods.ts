function length<T>(value: T): number {
    if (Array.isArray(value)) return value.slice().length;
    return 0;
}
function search<T>(value: T): string {
    if (Array.isArray(value)) return value.join("-") + "," + value.indexOf(2) + "," + value.map((x) => x).length;
    return "";
}
function chained<T>(value: T): string {
    const list = Array.isArray(value) ? value : undefined;
    return String(list?.slice().length) + String(list?.length) + String(list?.[1]);
}
function changed<T>(value: T): number {
    if (Array.isArray(value)) {
        value.push(3);
        return value.length;
    }
    return 0;
}
function bytes<T>(value: T): string {
    if (value instanceof Uint8Array) return value.slice(1).length + "," + value.indexOf(7);
    return "";
}
function fixed<T>(value: T): string {
    if (typeof value === "number") return value.toFixed(1);
    return "";
}
function main(): string {
    return [
        String(length([1, 2])),
        search([1, 2]),
        chained([1, 2]),
        chained(1),
        String(changed([1, 2])),
        bytes(new Uint8Array([5, 7])),
        fixed(2),
    ].join("|");
}
