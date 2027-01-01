// A `toJson` inserted into a `Record` is not type-checked, so it can return a
// value that is not a string. Reading that result as the JSON text throws a
// catchable TypeError rather than ending the run or emitting invalid JSON.
function main(): void {
    const record: Record<string, () => number[]> = {};
    const key: string = "toJson";
    record[key] = () => [1, 2];
    let message = "";
    try {
        JSON.stringify(record);
    } catch (e) {
        message = e.message;
    }
    assert(message !== "", "a non-string toJson result throws");

    // A Uint8Array is not a string either, even though its bytes could be read
    // as text.
    const bytes: Record<string, () => Uint8Array> = {};
    bytes[key] = () => new Uint8Array([65, 66, 67]);
    let bytesMessage = "";
    try {
        JSON.stringify([bytes]);
    } catch (e) {
        bytesMessage = e.message;
    }
    assert(bytesMessage === "toJson must return a string", "a Uint8Array toJson result throws");

    let nestedMessage = "";
    try {
        JSON.stringify({ k: bytes });
    } catch (e) {
        nestedMessage = e.message;
    }
    assert(nestedMessage === "toJson must return a string", "a nested Uint8Array toJson result throws");
}
