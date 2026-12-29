// expect-error: Property 'label' is missing in type '{}' but required in type '{ label: boolean; [key: number]: boolean }'.
function main(): void { const value: Record<number | "label", boolean> = {}; }
