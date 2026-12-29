// expect-error: Block-scoped variable 'uuid' used before its declaration.
import uuid from "submilli:uuid"; class Fake { v4(): string { return "x"; } } function main(): void { uuid.v4(); const uuid = new Fake(); }
