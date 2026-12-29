// expect-error: Module '"submilli:fs"' has no exported member 'fs'.
// expect-help: import the module namespace with `import fs from "submilli:fs";`
// expect-help: function appendText(path: string, content: string): void;
import { fs } from "submilli:fs";
function main(): void {}
