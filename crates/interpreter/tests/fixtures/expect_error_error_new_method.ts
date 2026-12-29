// expect-error: Property 'new' does not exist on type 'typeof Error'.
// expect-help: class `Error` has no static member `new`
function main(): string {
  const e = Error.new("boom");
  return e.message;
}
