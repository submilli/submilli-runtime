import { reader } from "@test/reader";
function main(): void {
    const receiver = { value: 21, read: reader() };
    assert(receiver.read() === 21, "cross-package function receiver");
}
