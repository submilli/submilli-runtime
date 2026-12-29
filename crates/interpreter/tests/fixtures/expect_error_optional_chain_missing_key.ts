// expect-error: Property 'missing' does not exist on type 'Headers'.
type Headers = { "content-type": string };

function main(): void {
  const h: Headers | null = { "content-type": "x" };
  const v = h?.["missing"];
}
