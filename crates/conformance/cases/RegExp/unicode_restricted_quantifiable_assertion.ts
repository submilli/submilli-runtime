// test262: test/built-ins/RegExp/unicode_restricted_quantifiable_assertion.js

function main(): void {
  const patterns = [
    "(?=.)*",
    "(?=.)+",
    "(?=.)?",
    "(?=.){1}",
    "(?=.){1,}",
    "(?=.){1,2}",
    "(?=.)*?",
    "(?=.)+?",
    "(?=.)??",
    "(?=.){1}?",
    "(?=.){1,}?",
    "(?=.){1,2}?",
    "(?!.)*",
    "(?!.)+",
    "(?!.)?",
    "(?!.){1}",
    "(?!.){1,}",
    "(?!.){1,2}",
    "(?!.)*?",
    "(?!.)+?",
    "(?!.)??",
    "(?!.){1}?",
    "(?!.){1,}?",
    "(?!.){1,2}?",
  ];
  for (const pattern of patterns) {
    let name = "none";
    try {
      RegExp(pattern, "u");
    } catch (error) {
      name = error instanceof SyntaxError ? "SyntaxError" : "other";
    }
    assertSameValue(name, "SyntaxError", pattern);
  }
}
