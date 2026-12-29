// expect-error: Type 'string | null | undefined' is not assignable to type 'string'.
function read(p: { b?: string | null }): string {
    if ("b" in p) { return p.b; }
    return "";
}
function main(): void {}
