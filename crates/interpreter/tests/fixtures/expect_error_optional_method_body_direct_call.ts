// expect-error: Cannot invoke an object which is possibly 'undefined'.
class Receiver { read?(): number { return 3; } }
function main(): void { new Receiver().read(); }
