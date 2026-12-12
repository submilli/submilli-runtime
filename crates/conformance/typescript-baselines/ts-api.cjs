// Compatibility layer over `typescript@7.1.0-beta` (`typescript/sync`,
// `typescript/fs`, `typescript/ast`), exposing the subset of the TypeScript
// compiler API used by the conformance baseline writer and porting tools.
const sync = require("typescript/sync");
const { createFileSystemWithLib } = require("typescript/fs");
const ast = require("typescript/ast");
const is = require("typescript/ast/is");
const scanner = require("typescript/ast/scanner");
const utils = require("typescript/ast/utils");

const { NodeFlags } = ast;
const SyntaxKind = { ...ast.SyntaxKind, EndOfFileToken: ast.SyntaxKind.EndOfFile };

let sharedApi = null;

function getApi() {
  if (!sharedApi) {
    sharedApi = new sync.API();
    process.once("beforeExit", closeApi);
    process.once("exit", closeApi);
  }
  return sharedApi;
}

function closeApi() {
  if (!sharedApi) return;
  const api = sharedApi;
  sharedApi = null;
  try {
    api.close();
  } catch {
    // Ignore close errors during shutdown.
  }
}

function createSourceFile(fileName, text) {
  const lease = getApi().createSourceFile(fileName, text);
  const sourceFile = lease.sourceFile;
  lease.dispose();
  return sourceFile;
}

function forEachChild(node, cb) {
  return node.forEachChild(cb);
}

function canHaveModifiers(node) {
  return node != null && "modifiers" in node;
}

function getModifiers(node) {
  if (!node || !Array.isArray(node.modifiers)) return undefined;
  const mods = node.modifiers.filter((m) => m.kind !== SyntaxKind.Decorator);
  return mods.length ? mods : undefined;
}

function isIterationStatement(node) {
  switch (node.kind) {
    case SyntaxKind.ForStatement:
    case SyntaxKind.ForInStatement:
    case SyntaxKind.ForOfStatement:
    case SyntaxKind.WhileStatement:
    case SyntaxKind.DoStatement:
      return true;
    default:
      return false;
  }
}

function isCaseOrDefaultClause(node) {
  return is.isCaseClause(node) || is.isDefaultClause(node);
}

function isOptionalChain(node) {
  return Boolean(node && (node.flags & NodeFlags.OptionalChain));
}

function isExpressionWithTypeArgumentsInClassExtendsClause(node) {
  return (
    node != null &&
    is.isExpressionWithTypeArguments(node) &&
    node.parent != null &&
    is.isHeritageClause(node.parent) &&
    node.parent.token === SyntaxKind.ExtendsKeyword &&
    node.parent.parent != null &&
    is.isClassLikeDeclaration(node.parent.parent)
  );
}

function isPartOfTypeNode(node) {
  if (
    SyntaxKind.FirstTypeNode <= node.kind &&
    node.kind <= SyntaxKind.LastTypeNode
  ) {
    return true;
  }
  if (
    node.parent?.kind === SyntaxKind.LiteralType ||
    (node.parent?.kind === SyntaxKind.PrefixUnaryExpression &&
      node.parent.parent?.kind === SyntaxKind.LiteralType)
  ) {
    return true;
  }
  switch (node.kind) {
    case SyntaxKind.AnyKeyword:
    case SyntaxKind.UnknownKeyword:
    case SyntaxKind.NumberKeyword:
    case SyntaxKind.BigIntKeyword:
    case SyntaxKind.ObjectKeyword:
    case SyntaxKind.BooleanKeyword:
    case SyntaxKind.StringKeyword:
    case SyntaxKind.SymbolKeyword:
    case SyntaxKind.UndefinedKeyword:
    // TypeScript's own `IsPartOfTypeNode` (internal/ast/utilities.go) includes
    // `KindNullKeyword`, so `.types` baselines omit `null` entries.
    case SyntaxKind.NullKeyword:
    case SyntaxKind.NeverKeyword:
    case SyntaxKind.IntrinsicKeyword:
      return true;
    case SyntaxKind.VoidKeyword:
      return node.parent?.kind !== SyntaxKind.VoidExpression;
    case SyntaxKind.ExpressionWithTypeArguments:
      return !isExpressionWithTypeArgumentsInClassExtendsClause(node);
    case SyntaxKind.TypeParameter:
      return (
        node.parent != null &&
        (node.parent.kind === SyntaxKind.MappedType ||
          node.parent.kind === SyntaxKind.InferType)
      );
    case SyntaxKind.Identifier:
    case SyntaxKind.QualifiedName:
    case SyntaxKind.PropertyAccessExpression:
    case SyntaxKind.ComputedPropertyName:
    case SyntaxKind.ThisKeyword: {
      let cur = node;
      while (
        cur.parent &&
        (cur.parent.kind === SyntaxKind.QualifiedName ||
          cur.parent.kind === SyntaxKind.PropertyAccessExpression)
      ) {
        cur = cur.parent;
      }
      return isPartOfTypeNodeInParent(cur);
    }
    default:
      return false;
  }
}

function isPartOfTypeNodeInParent(node) {
  const parent = node.parent;
  if (!parent) return false;
  if (parent.kind === SyntaxKind.TypeQuery) return false;
  if (parent.kind === SyntaxKind.ImportType) return !parent.isTypeOf;
  if (parent.kind === SyntaxKind.TypePredicate) return parent.type === node;
  if (SyntaxKind.FirstTypeNode <= parent.kind && parent.kind <= SyntaxKind.LastTypeNode) {
    return true;
  }
  switch (parent.kind) {
    case SyntaxKind.ExpressionWithTypeArguments:
      return !isExpressionWithTypeArgumentsInClassExtendsClause(parent);
    case SyntaxKind.TypeParameter:
      return node === parent.constraint || node === parent.defaultType;
    case SyntaxKind.VariableDeclaration:
    case SyntaxKind.Parameter:
    case SyntaxKind.PropertyDeclaration:
    case SyntaxKind.PropertySignature:
    case SyntaxKind.FunctionDeclaration:
    case SyntaxKind.FunctionExpression:
    case SyntaxKind.ArrowFunction:
    case SyntaxKind.Constructor:
    case SyntaxKind.MethodDeclaration:
    case SyntaxKind.MethodSignature:
    case SyntaxKind.GetAccessor:
    case SyntaxKind.SetAccessor:
    case SyntaxKind.CallSignature:
    case SyntaxKind.ConstructSignature:
    case SyntaxKind.IndexSignature:
    case SyntaxKind.TypeAssertionExpression:
    case SyntaxKind.AsExpression:
    case SyntaxKind.SatisfiesExpression:
      return node === parent.type;
    case SyntaxKind.CallExpression:
    case SyntaxKind.NewExpression:
    case SyntaxKind.TaggedTemplateExpression:
      return Array.isArray(parent.typeArguments) && parent.typeArguments.includes(node);
    default:
      return false;
  }
}

function isExpressionNode(node) {
  switch (node.kind) {
    case SyntaxKind.SuperKeyword:
    case SyntaxKind.NullKeyword:
    case SyntaxKind.TrueKeyword:
    case SyntaxKind.FalseKeyword:
    case SyntaxKind.RegularExpressionLiteral:
    case SyntaxKind.ArrayLiteralExpression:
    case SyntaxKind.ObjectLiteralExpression:
    case SyntaxKind.PropertyAccessExpression:
    case SyntaxKind.ElementAccessExpression:
    case SyntaxKind.CallExpression:
    case SyntaxKind.NewExpression:
    case SyntaxKind.TaggedTemplateExpression:
    case SyntaxKind.AsExpression:
    case SyntaxKind.TypeAssertionExpression:
    case SyntaxKind.SatisfiesExpression:
    case SyntaxKind.NonNullExpression:
    case SyntaxKind.ParenthesizedExpression:
    case SyntaxKind.FunctionExpression:
    case SyntaxKind.ClassExpression:
    case SyntaxKind.ArrowFunction:
    case SyntaxKind.VoidExpression:
    case SyntaxKind.DeleteExpression:
    case SyntaxKind.TypeOfExpression:
    case SyntaxKind.PrefixUnaryExpression:
    case SyntaxKind.PostfixUnaryExpression:
    case SyntaxKind.BinaryExpression:
    case SyntaxKind.ConditionalExpression:
    case SyntaxKind.SpreadElement:
    case SyntaxKind.TemplateExpression:
    case SyntaxKind.NoSubstitutionTemplateLiteral:
    case SyntaxKind.OmittedExpression:
    case SyntaxKind.JsxElement:
    case SyntaxKind.JsxSelfClosingElement:
    case SyntaxKind.JsxFragment:
    case SyntaxKind.YieldExpression:
    case SyntaxKind.AwaitExpression:
    case SyntaxKind.MetaProperty:
      return true;
    case SyntaxKind.QualifiedName: {
      let cur = node;
      while (cur.parent && cur.parent.kind === SyntaxKind.QualifiedName) {
        cur = cur.parent;
      }
      return cur.parent != null && cur.parent.kind === SyntaxKind.TypeQuery;
    }
    case SyntaxKind.JSDocNameReference:
      return false;
    case SyntaxKind.PrivateIdentifier:
      return (
        node.parent != null &&
        node.parent.kind === SyntaxKind.BinaryExpression &&
        node.parent.left === node &&
        node.parent.operatorToken.kind === SyntaxKind.InKeyword
      );
    case SyntaxKind.Identifier:
      if (node.parent && node.parent.kind === SyntaxKind.TypeQuery) return true;
    // fall through
    case SyntaxKind.NumericLiteral:
    case SyntaxKind.BigIntLiteral:
    case SyntaxKind.StringLiteral:
    case SyntaxKind.ThisKeyword: {
      const parent = node.parent;
      if (!parent) return false;
      switch (parent.kind) {
        case SyntaxKind.VariableDeclaration:
        case SyntaxKind.Parameter:
        case SyntaxKind.PropertyDeclaration:
        case SyntaxKind.PropertySignature:
        case SyntaxKind.EnumMember:
        case SyntaxKind.PropertyAssignment:
        case SyntaxKind.BindingElement:
          return parent.initializer === node;
        case SyntaxKind.ExpressionStatement:
        case SyntaxKind.IfStatement:
        case SyntaxKind.DoStatement:
        case SyntaxKind.WhileStatement:
        case SyntaxKind.ReturnStatement:
        case SyntaxKind.WithStatement:
        case SyntaxKind.SwitchStatement:
        case SyntaxKind.CaseClause:
        case SyntaxKind.ThrowStatement:
        case SyntaxKind.ExpressionWithTypeArguments:
          return parent.expression === node;
        case SyntaxKind.ForStatement:
          return (
            parent.initializer === node ||
            parent.condition === node ||
            parent.incrementor === node
          );
        case SyntaxKind.ForInStatement:
        case SyntaxKind.ForOfStatement:
          return parent.initializer === node || parent.expression === node;
        case SyntaxKind.TypeAssertionExpression:
        case SyntaxKind.AsExpression:
        case SyntaxKind.SatisfiesExpression:
          return parent.expression === node;
        case SyntaxKind.TemplateSpan:
          return parent.expression === node;
        case SyntaxKind.ComputedPropertyName:
          return parent.expression === node;
        case SyntaxKind.Decorator:
        case SyntaxKind.JsxExpression:
        case SyntaxKind.JsxSpreadAttribute:
        case SyntaxKind.SpreadAssignment:
          return true;
        case SyntaxKind.ExportAssignment:
          return parent.expression === node;
        case SyntaxKind.ShorthandPropertyAssignment:
          return parent.objectAssignmentInitializer === node;
        case SyntaxKind.PropertyAccessExpression:
          return parent.expression === node;
        case SyntaxKind.ElementAccessExpression:
          return parent.expression === node || parent.argumentExpression === node;
        case SyntaxKind.CallExpression:
        case SyntaxKind.NewExpression:
          return (
            parent.expression === node ||
            (Array.isArray(parent.arguments) && parent.arguments.includes(node))
          );
        case SyntaxKind.TaggedTemplateExpression:
          return parent.tag === node || parent.template === node;
        case SyntaxKind.ArrayLiteralExpression:
        case SyntaxKind.ParenthesizedExpression:
        case SyntaxKind.DeleteExpression:
        case SyntaxKind.TypeOfExpression:
        case SyntaxKind.VoidExpression:
        case SyntaxKind.AwaitExpression:
        case SyntaxKind.YieldExpression:
        case SyntaxKind.PrefixUnaryExpression:
        case SyntaxKind.PostfixUnaryExpression:
        case SyntaxKind.NonNullExpression:
        case SyntaxKind.BinaryExpression:
        case SyntaxKind.ConditionalExpression:
        case SyntaxKind.SpreadElement:
        case SyntaxKind.ArrowFunction:
          return true;
        default:
          return false;
      }
    }
    default:
      return false;
  }
}

function getSourceTextOfNodeFromSourceFile(sourceFile, node) {
  const start = scanner.skipTrivia(sourceFile.text, node.pos);
  return sourceFile.text.slice(start, node.end);
}

function questionTokenOf(node) {
  if (!node) return undefined;
  if (node.questionToken) return node.questionToken;
  return node.postfixToken?.kind === SyntaxKind.QuestionToken ? node.postfixToken : undefined;
}

function postfixTokenOf(node) {
  return node?.questionToken ?? node?.exclamationToken ?? node?.postfixToken;
}

function createScanner(first, ...rest) {
  if (typeof first === "number") {
    return scanner.createScanner(...rest);
  }
  return scanner.createScanner(first, ...rest);
}

const DECLARATION_KINDS = new Set([
  SyntaxKind.VariableDeclaration,
  SyntaxKind.Parameter,
  SyntaxKind.BindingElement,
  SyntaxKind.PropertySignature,
  SyntaxKind.PropertyDeclaration,
  SyntaxKind.PropertyAssignment,
  SyntaxKind.ShorthandPropertyAssignment,
  SyntaxKind.MethodSignature,
  SyntaxKind.MethodDeclaration,
  SyntaxKind.GetAccessor,
  SyntaxKind.SetAccessor,
  SyntaxKind.FunctionDeclaration,
  SyntaxKind.FunctionExpression,
  SyntaxKind.ClassDeclaration,
  SyntaxKind.ClassExpression,
  SyntaxKind.InterfaceDeclaration,
  SyntaxKind.TypeAliasDeclaration,
  SyntaxKind.EnumDeclaration,
  SyntaxKind.EnumMember,
  SyntaxKind.ModuleDeclaration,
  SyntaxKind.ImportEqualsDeclaration,
  SyntaxKind.ImportClause,
  SyntaxKind.NamespaceImport,
  SyntaxKind.ImportSpecifier,
  SyntaxKind.NamespaceExport,
  SyntaxKind.ExportSpecifier,
  SyntaxKind.NamespaceExportDeclaration,
  SyntaxKind.TypeParameter,
  SyntaxKind.JsxAttribute,
]);

function isDeclarationName(node) {
  return (
    node != null &&
    node.parent != null &&
    !is.isBindingPattern(node) &&
    DECLARATION_KINDS.has(node.parent.kind) &&
    node.parent.name === node
  );
}

function flattenDiagnosticMessageText(diagnostic, newLine = " ", indent = "") {
  if (typeof diagnostic === "string") return diagnostic;
  let out = indent + diagnostic.text;
  if (diagnostic.messageChain) {
    for (const child of diagnostic.messageChain) {
      out += newLine + flattenDiagnosticMessageText(child, newLine, indent + "  ");
    }
  }
  return out;
}

module.exports = {
  ...ast,
  ...is,
  ...scanner,
  ...utils,
  ...sync,
  SyntaxKind,
  createFileSystemWithLib,
  getApi,
  closeApi,
  createSourceFile,
  createScanner,
  questionTokenOf,
  postfixTokenOf,
  forEachChild,
  canHaveModifiers,
  getModifiers,
  isGetAccessor: is.isGetAccessorDeclaration,
  isSetAccessor: is.isSetAccessorDeclaration,
  isParameter: is.isParameterDeclaration,
  isMethodSignature: is.isMethodSignatureDeclaration,
  isPropertySignature: is.isPropertySignatureDeclaration,
  isFunctionLike: is.isFunctionLikeDeclaration,
  isClassLike: is.isClassLikeDeclaration,
  isIterationStatement,
  isCaseOrDefaultClause,
  isOptionalChain,
  isExpressionWithTypeArgumentsInClassExtendsClause,
  isDeclarationName,
  isPartOfTypeNode,
  isExpressionNode,
  getSourceTextOfNodeFromSourceFile,
  flattenDiagnosticMessageText,
};
