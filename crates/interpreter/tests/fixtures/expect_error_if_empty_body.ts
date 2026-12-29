// expect-error: The body of an 'if' statement cannot be the empty statement.
// `if (c);` detaches the block meant to follow it, so unlike a loop it has no empty body.
function main(): void {
  const c = true;
  if (c);
}
