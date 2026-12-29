// expect-error: Property 'lenght' does not exist on type 'number[]'. Did you mean 'length'?
// expect-error: Property 'lenght' does not exist on type 'string'. Did you mean 'length'?
// expect-help: did you mean `length`?
function main(): void {
  const a: number[] = [1];
  const b: number[] | null = a;
  const s: string = "abc";
  const t: string | null = s;
  console.log(a.lenght);
  console.log(b?.lenght);
  console.log(s.lenght);
  console.log(t?.lenght);
}
