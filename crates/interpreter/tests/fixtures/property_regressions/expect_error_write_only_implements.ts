// expect-error: Class 'WriteOnly' incorrectly implements interface 'Bag'.
// expect-help: member `note` is write-only (no getter)
interface Bag { note: string; }
class WriteOnly implements Bag {
    set note(value: string) {}
}
function main(): void {}
