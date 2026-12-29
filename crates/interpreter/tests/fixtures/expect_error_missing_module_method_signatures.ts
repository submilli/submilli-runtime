// expect-error: Property 'readTex' does not exist on type 'typeof import("submilli:fs")'.
// expect-help: package `submilli:fs` does not export `readTex`
// expect-help: did you mean `readText`?
// expect-help: function readText(path: string): string;
import fs from "submilli:fs";
function main(): void { fs.readTex("/input"); }
