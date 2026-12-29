// expect-error: Type 'Chain<string>' is not assignable to type 'Chain<number>'.
type Chain<T> = { v: T; next: Chain<Chain<T>> | null };
function main(): void { const tip: Chain<string> = {v:"wrong",next:null}; const nested: Chain<Chain<number>> = {v:tip,next:null}; }
