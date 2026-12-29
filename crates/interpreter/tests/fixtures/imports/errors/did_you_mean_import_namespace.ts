// expect-help: import uuid from "submilli:uuid"
// expect-error: Cannot find name 'uuid'.
function main(): void {
  uuid.v4();
}
