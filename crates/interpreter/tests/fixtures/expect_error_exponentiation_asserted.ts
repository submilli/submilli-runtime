// expect-error: An unary expression with the '-' operator is not allowed in the left-hand side of an exponentiation expression. Consider enclosing the expression in parentheses.
// expect-help: choose the grouping explicitly: `(-x) ** 2` or `-(x ** 2)`
function main(): void { const x: number = 3; console.log(-x! ** 2); }
