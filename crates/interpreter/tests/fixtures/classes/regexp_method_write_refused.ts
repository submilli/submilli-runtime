// A call on a `RegExp` runs its method through the vtable, which an own
// property can't shadow, so a write naming one of its methods throws a
// `TypeError` (JavaScript would shadow the method), as on a `Map`.
function main(): void {
  const re: unknown = /a/;
  const target = re as { test: unknown };
  let refused = false;
  try {
    target.test = 1;
  } catch (e: TypeError) {
    refused = e.message.includes("test");
  }
  assert(refused, "writing a RegExp method throws a TypeError");
}
