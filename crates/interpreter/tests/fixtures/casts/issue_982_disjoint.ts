// expect-error: Conversion of type 'boolean' to type 'string' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
// expect-help: re-check the target — a typed value is usually usable directly. For a deliberate dynamic reinterpretation, cast through `unknown`: `x as unknown as string`
function main(): void { const x = true as string; }
