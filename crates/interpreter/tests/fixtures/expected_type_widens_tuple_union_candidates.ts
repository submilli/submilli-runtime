// Under an expected type that names an enum, a type argument bound to some of
// its members takes the enum, so any member can be written back.
enum Kind {
  Header = "Header",
  List = "List",
}
enum Style {
  Tree,
  Standard,
  Mini,
}

function pairs<K, V>(entries: [K, V][]): Map<K, V> {
  return new Map(entries);
}

function main(): void {
  const styles: Map<Kind, Style[]> = new Map([
    [Kind.Header, [Style.Standard, Style.Mini]],
    [Kind.List, [Style.Tree]],
  ]);
  styles.get(Kind.List)?.push(Style.Standard);
  assert(styles.get(Kind.List)?.length === 2, "a wider element written into an entry's array");

  const first: Map<Kind, Style> = pairs([
    [Kind.Header, Style.Tree],
    [Kind.List, Style.Mini],
  ]);
  first.set(Kind.Header, Style.Standard);
  assert(first.get(Kind.Header) === Style.Standard, "a wider value written back");
}
