// expect-error: `as` to `Tree<number>` is not yet supported: recursive interface types aren't supported as `as` targets
// expect-error: `as` to `PlainTree` is not yet supported: recursive interface types aren't supported as `as` targets
interface Tree<T> { [key: string]: Tree<T> | T; }
interface PlainTree { [key: string]: PlainTree | number; }
function main(): void {
  const value: unknown = { branch: { leaf: "wrong" } };
  const generic = value as Tree<number>;
  const plain = value as PlainTree;
}
