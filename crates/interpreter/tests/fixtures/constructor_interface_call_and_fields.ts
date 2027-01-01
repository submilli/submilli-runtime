// A constructor held at an interface with a call signature and fields: calls,
// fields, methods and an absent optional field.
interface Numeric {
  (value: string): number;
  MAX_SAFE_INTEGER: number;
  isInteger(value: unknown): boolean;
  absent?: string;
}
interface NumericFields {
  (value: string): number;
  isInteger: (value: unknown) => boolean;
  parseInt: (text: string, radix?: number) => number;
}
interface TextualFields {
  (value: number): string;
  fromCharCode: (...codes: number[]) => string;
}
interface FunctionMeta { (value: string): number; length?: number; }
let order = "";
function numbers(): Numeric {
  order += "receiver;";
  return Number;
}
function inspect(number: Numeric): number {
  assert(number.isInteger(3));
  return number.MAX_SAFE_INTEGER;
}
function main(): void {
  // The structural view preserves the function's existing public length.
  // Native-constructor length metadata itself is tracked separately in SUB-1829.
  const numberMeta: FunctionMeta = Number;
  assert(typeof numberMeta.length === "number");
  const number: Numeric = Number;
  assert(number("3") === 3);
  assert(number.MAX_SAFE_INTEGER === 9007199254740991);
  assert(number.absent === undefined);
  assert(inspect(Number) === 9007199254740991);
  assert(numbers().MAX_SAFE_INTEGER === 9007199254740991);
  assert(order === "receiver;");
  const numberFields: NumericFields = Number;
  assert(numberFields("3") === 3);
  const integer = numberFields.isInteger;
  assert(integer(3) && integer.length === 1);
  assert(numberFields.parseInt("10") === 10);
  const textFields: TextualFields = String;
  assert(textFields(42) === "42");
  const chars = textFields.fromCharCode;
  assert(chars(72, 105) === "Hi");
}
