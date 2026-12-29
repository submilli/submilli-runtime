// expect-error: Cannot invoke an object which is possibly 'undefined'.
class Receiver { read?(): number { return 3; } }
function call(receiver: Receiver | null): number | undefined { return receiver?.read(); }
function main(): void { call(new Receiver()); }
