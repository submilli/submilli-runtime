// An `unknown` annotation binds the caught `Error`, as an untyped binding does:
// its fields are read and it is thrown again without a test.
function main(): void {
    let message = "";
    try {
        throw new Error("plain");
    } catch (e: unknown) {
        message = e.message;
    }
    assert(message === "plain", "unknown catch binds Error");

    let rethrown = false;
    try {
        try {
            throw new TypeError("rethrow");
        } catch (e: unknown) {
            throw e;
        }
    } catch (e) {
        rethrown = e instanceof TypeError && e.message === "rethrow";
    }
    assert(rethrown, "an unknown binding is thrown again");
}
