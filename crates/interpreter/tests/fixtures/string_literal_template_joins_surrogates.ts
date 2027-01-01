// A template of constant parts has a literal type, so one whose parts are the
// two halves of a surrogate pair has the type of the joined character, as a
// `case` too.
type Face = "\u{1F600}" | "x";

function isFace(k: Face): boolean {
  switch (k) {
    case `\ud83d${"\ude00"}`:
      return true;
    case "x":
      return false;
  }
}

function main(): void {
  const pair: Face = `\ud83d${"\ude00"}`;
  assert(isFace(pair), "a template joins the halves");
  const summed: Face = `${"\ud83d" + "\ude00"}`;
  assert(isFace(summed), "constant folding joins the halves");
  assert(!isFace("x"), "another character");
}
