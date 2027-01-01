interface Result { a: number; b?: number; }
interface Named { label: string; }
type Link = { value: number; next?: Link };
function main(): void {
  const original = { a: 1 };
  const contextual: Result = { ...original };
  contextual.b = 4;
  assert(contextual.b === 4, "contextual interface optional slot is writable");
  const structural: { a: number; b?: number } = { ...original };
  structural.b = 5;
  assert(structural.b === 5, "contextual structural optional slot is writable");
  const absent: { a?: string | null } = {};
  const merged = { a: 123, ...absent };
  const required: number | string | null = merged.a;
  assert(required === 123, "optional nullable absence keeps earlier value and type");

  const wide = { tag: 1, payload: { label: 5 }, extra: 7 };
  const view: { tag: number } | { tag: number; payload: Named } = wide as { tag: number } | { tag: number; payload: Named };
  const checked = { payload: { label: "keep" }, ...view };
  assert((checked.payload.label as unknown) === 5, "spread copies own property of cast value");
  assert(JSON.stringify(checked) === '{"extra":7,"payload":{"label":5},"tag":1}', "spread copies all runtime fields");
  const { tag: omittedTag, ...rest } = view;
  assert(omittedTag === 1, "object rest extracts named property");
  assert(JSON.stringify(rest) === '{"extra":7,"payload":{"label":5}}', "object rest copies remaining runtime fields without filtering");

  const hidden = { tag: 2, node: { value: "wrong" } };
  const recursive: { tag: number } | { tag: number; node: Link } = hidden as { tag: number } | { tag: number; node: Link };
  const copied = { node: { value: 9 }, ...recursive };
  assert((copied.node.value as unknown) === "wrong", "spread copies recursive runtime field without filtering");
  assert(JSON.stringify(copied) === '{"node":{"value":"wrong"},"tag":2}', "spread serializes copied runtime field");

  const match = /a/.exec("a");
  assert(match !== null, "regexp matches");
  if (match !== null) {
    const matchObj: { readonly index: number; readonly input: string } = match;
    const { index: matchIndex, ...matchRest } = matchObj;
    assert(matchIndex === 0, "object rest reads named property from RegExpMatchArray");
    assert(!("index" in matchRest), "object rest omits excluded key on indexed source");
  }
}
