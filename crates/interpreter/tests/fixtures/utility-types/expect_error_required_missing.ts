// expect-error: Property 'age' is missing in type '{ name: string }' but required in type 'Required<User>'.
interface User { name: string; age?: number }
function main(): void { const user: Required<User> = { name: "n" }; }
