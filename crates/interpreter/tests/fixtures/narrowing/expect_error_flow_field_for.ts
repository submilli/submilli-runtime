// expect-error: 'o.value' is possibly 'null'.
// expect-help: the receiver can be `null`
class Inner { n: number = 1; }
class Outer { value: Inner | null = new Inner(); }
function main(): void {
 const o = new Outer(); let i = 0;
 if(o.value !== null) { for(let i = 0; i < 3; i = i + 1) { const n = o.value.n; o.value = null;  }  }
}
