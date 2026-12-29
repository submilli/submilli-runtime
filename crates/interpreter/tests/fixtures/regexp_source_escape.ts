// `source` is the pattern as a regular expression literal writes it, so
// `/source/flags`, the regex's string, reads as the same regex: a `/` outside
// a class and every line terminator are escaped, and an empty pattern is
// `(?:)`.
function check(pattern: string, source: string): void {
  const re = new RegExp(pattern);
  assert(re.source === source, `source of ${JSON.stringify(pattern)}: ${re.source}`);
  assert(String(re) === "/" + source + "/", `string of ${JSON.stringify(pattern)}`);
  const copy = new RegExp(re);
  assert(copy.source === source, `a copy's source of ${JSON.stringify(pattern)}: ${copy.source}`);
}

function main(): void {
  check("a", "a");
  check("a/b", "a\\/b");
  check("/y/", "\\/y\\/");
  check("a\\/b", "a\\/b");
  check("\\\\/", "\\\\\\/");
  check("[/]", "[/]");
  check("[/\\]/]/", "[/\\]/]\\/");
  check("\\[/", "\\[\\/");
  check("", "(?:)");
  check("a\nb", "a\\nb");
  check("a\\\nb", "a\\nb");
  check("[\n]", "[\\n]");
  check("\r\u2028\u2029", "\\r\\u2028\\u2029");

  assert(/a\/b/.source === "a\\/b", "a literal's source");
  assert(`${new RegExp("/", "gi")}` === "/\\//gi", "with flags");
  const path = new RegExp("^/v1/(\\w+)$");
  assert(path.exec("/v1/users")?.[1] === "users", "matching is unchanged");
  assert(new RegExp(path).test("/v1/users"), "and so is a copy's");
  assert(new RegExp(new RegExp("a\nb")).test("a\nb"), "a copy matches the line terminator");
  assert(new RegExp(new RegExp("\u2028")).test("\u2028"), "and a line separator");
}
