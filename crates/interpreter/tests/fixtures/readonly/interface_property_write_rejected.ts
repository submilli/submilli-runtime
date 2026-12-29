// expect-error: Cannot assign to 'id' because it is a read-only property.
// expect-help: cannot assign to readonly property `id`
interface Issue {
  readonly id: string;
  title: string;
}

export function main(): string {
  const issue: Issue = { id: "a", title: "t" };
  issue.id = "b";
  return issue.title;
}
