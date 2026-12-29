// expect-error: Cannot redeclare identifier 'e' in catch clause.
function main(): void { try { throw new Error("x"); } catch(e) { const e = "x"; } }
