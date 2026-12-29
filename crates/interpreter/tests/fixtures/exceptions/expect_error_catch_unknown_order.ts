// expect-error: unreachable `catch` clause: `TypeError` extends `Error`, which an earlier clause already catches
function main(): void {
    try { throw new Error("boom"); }
    catch (e: unknown) { }
    catch (e: TypeError) { }
}
