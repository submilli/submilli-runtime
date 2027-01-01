// An arrow's return type that is one parenthesized type.
interface Point {
  x: number;
  y: number;
}

function main(): string {
  // A parenthesized single name. `(T)` is spelled like v1's rejected bare parameter
  // list, and the `=>` that would tell them apart is the body's here — so in return
  // position the parens always group.
  const grouped = (): (number) => 9;
  assert(grouped() === 9);

  const groupedNominal = (): (Point) => ({ x: 1, y: 2 });
  assert(groupedNominal().x === 1);

  const groupedPredicate = (v: unknown): v is (string) => typeof v === "string";
  assert(groupedPredicate("s"));

  const groupedRight = (): null | (number) => 13;
  assert(groupedRight() === 13);

  const groupedTuple = (): ([number, number]) => [14, 15];
  assert(groupedTuple()[1] === 15);

  const groupedObject = (): ({ a: number }) => ({ a: 16 });
  assert(groupedObject().a === 16);

  const groupedWithParams = (x: number, y: number): (number) => x + y;
  assert(groupedWithParams(8, 9) === 17);

  const groupedBlockBody = (): (number) => {
    return 18;
  };
  assert(groupedBlockBody() === 18);

  const groupedNestedArrow = (): ((v: number) => (number)) =>
    (v: number): (number) => v + 1;
  assert(groupedNestedArrow()(18) === 19);

  const groupedInTemplate = `${((): (number) => 20)()}`;
  assert(groupedInTemplate === "20");

  return "ok";
}
