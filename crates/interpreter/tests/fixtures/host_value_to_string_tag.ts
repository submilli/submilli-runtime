// A value a `submilli:` function returns converts to a string by its
// interface's name, as JavaScript names a `TextEncoder` by its class's tag.
import * as fs from "submilli:fs";
import * as url from "submilli:url";

// `FileWriter` stays structural.
interface Closes { close(): void }
function show(value: Closes): string {
  return String(value);
}

function main(): void {
  const parsed = url.parse("https://a.example/x");
  const erased: unknown = parsed;
  assert(String(parsed) === "[object URL]", String(parsed));
  assert(String(erased) === "[object URL]", "through `unknown`");
  assert(`${parsed}` === "[object URL]", "in a template");
  assert([parsed, parsed].join() === "[object URL],[object URL]", "in an array's join");

  // One without properties too.
  const writer = fs.writer("/b.txt");
  assert(String(writer) === "[object FileWriter]", String(writer));
  assert(show(writer) === "[object FileWriter]", "through an interface");
  writer.close();
  assert(String(writer) === "[object FileWriter]", "once closed");

  // A plain object has no tag.
  fs.writeText("/a.txt", "hi");
  assert(String(fs.stat("/a.txt")) === "[object Object]", "a plain object");
}
