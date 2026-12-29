// expect-error: Argument of type '(arg0: number) => string' is not assignable to parameter of type '(arg0: number) => number'.
function mk<F extends (n: number) => number>(read: F): number { return read(1); }
function main(): void { mk(n => { return "bad"; }); }
