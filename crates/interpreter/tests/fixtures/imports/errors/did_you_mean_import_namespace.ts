// expect-error: Cannot find name 'uuid'.
// expect-help: import uuid from "submilli:uuid"
function main(): void {
  uuid.v4();
}
