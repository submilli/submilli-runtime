// expect-error: Cannot find module 'node:fs' or its corresponding type declarations.
// expect-help: package `node:fs` not found
// expect-help: packages loaded for this compilation (not the full catalog)
// expect-help: use your package-discovery tool
import { readFileSync } from "node:fs";
function main(): void {}
