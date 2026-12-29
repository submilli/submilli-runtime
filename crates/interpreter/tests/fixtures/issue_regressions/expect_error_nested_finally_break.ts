// expect-error: Fallthrough case in switch.
// expect-help: no fallthrough
// expect-error: Function lacks ending return statement and return type does not include 'undefined'.
function f(a: number, b: number): number {
 switch (a) {
 case 1:
   switch (b) {
   case 1: try { return 1; } finally { break; }
   default: return 2;
   }
 case 2: return 3;
 default: return 4;
 }
}
function main(): void { console.log(f(1, 1)); }
