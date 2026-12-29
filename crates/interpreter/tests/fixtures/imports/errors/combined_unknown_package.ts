// expect-error: Cannot find module 'submilli:does-not-exist' or its corresponding type declarations.
// expect-help: package `submilli:does-not-exist` not found
import Math, { JSON } from "submilli:does-not-exist";

function main(): void {}
