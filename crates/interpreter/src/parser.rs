use crate::compiler_error::{CompileError, CompilerFailure, CompilerStage};
use crate::typescript_messages as ts;
use crate::{
    ArrayLiteralElement, ArrowBody, Ast, BinOp, Binding, CatchClause, ClassMember, Diagnostic,
    EnumInitializer, EnumMember, ExportedDecl, Expr, ExprId, ExprKind, FileId, Ident, ImportKind,
    ImportSpecifier, ObjectLiteralField, ObjectLiteralMember, ObjectPatternField, ParamDecl,
    PostfixOp, Severity, Span, Stmt, StmtId, StmtKind, SwitchCase, SwitchDefault, Token, TokenKind,
    TypeAnnotation, TypeAnnotationField, TypeAnnotationKind, UnOp,
};

const MAX_ERRORS: usize = 20;
// Counts recursive grammar entries, not delimiters: expression precedence and
// mixed statement/type nesting share this budget on a 2 MiB worker stack.
const MAX_PARSE_DEPTH: usize = 128;

/// Names a type declaration may not take, as in TypeScript.
const BUILT_IN_TYPE_NAMES: &[&str] = &[
    "any",
    "bigint",
    "boolean",
    "never",
    "number",
    "object",
    "string",
    "symbol",
    "undefined",
    "unknown",
    "void",
];

/// Where a type is being parsed. Only one production depends on it: `(T)`, spelled
/// identically as a grouped type and as v1's rejected bare parameter list, is decided by
/// whether a `=>` follows the matching `)`. In an arrow's return annotation that `=>` is
/// the *body's*, so the tie-break has no signal there and `(T)` groups — which loses
/// nothing, since a bare parameter list is rejected outright in every position.
#[derive(Clone, Copy, PartialEq)]
enum TypePos {
    Anywhere,
    ArrowReturn,
}

/// Compatibility adapter for tools that consume parser diagnostics.
pub fn parse(source: &str, tokens: Vec<Token>, file: FileId) -> (Ast, Vec<Diagnostic>) {
    match parse_checked(source, tokens, file) {
        Ok(result) => result,
        Err(error) => (Ast::new(), error.into_diagnostics(file)),
    }
}

pub fn parse_checked(
    source: &str,
    tokens: Vec<Token>,
    file: FileId,
) -> Result<(Ast, Vec<Diagnostic>), CompileError> {
    crate::source::SourceError::check_source_len(source.len())
        .map_err(|error| error.into_compiler_failure(CompilerStage::Parse))?;
    validate_token_stream(source, &tokens, file).map_err(|message| CompilerFailure::Internal {
        stage: CompilerStage::Parse,
        span: None,
        message: message.into(),
    })?;
    let eof = tokens
        .last()
        .cloned()
        .unwrap_or_else(|| Token::new(TokenKind::Eof, Span::at(file)));
    let mut p = Parser {
        source,
        tokens,
        split_type_tokens: Vec::new(),
        file,
        pos: 0,
        ast: Ast::new(),
        diagnostics: Vec::new(),
        block_depth: 0,
        class_member_body_depth: 0,
        function_expression_body_depth: 0,
        in_function_declaration: false,
        recursion_depth: 0,
        recursion_limit_span: None,
        resume_at_next_member: false,
        last_as_type_end: None,
        trailing_declarators: Vec::new(),
        eof,
        fatal: None,
    };
    p.parse_program();
    if p.fatal.is_none() {
        p.reject_use_strict_with_non_simple_params();
    }
    if let Some(span) = p.recursion_limit_span {
        p.fatal = Some(CompilerFailure::Limit {
            stage: CompilerStage::Parse,
            span: Some(span),
            message: "parser recursion limit exceeded".into(),
            help: vec!["simplify nested syntax or split it into separate declarations".into()],
        });
    }
    if let Some(fatal) = p.fatal {
        return Err(CompileError {
            diagnostics: p.diagnostics,
            fatal: Some(fatal),
        });
    }
    p.ast
        .validate_source(source, file)
        .map_err(|error| CompileError {
            diagnostics: p.diagnostics.clone(),
            fatal: Some(error.into_compiler_failure(CompilerStage::Parse)),
        })?;
    crate::tree_height::check_syntax(&p.ast).map_err(|fatal| CompileError {
        diagnostics: p.diagnostics.clone(),
        fatal: Some(fatal),
    })?;
    Ok((p.ast, p.diagnostics))
}

fn validate_token_stream(source: &str, tokens: &[Token], file: FileId) -> Result<(), &'static str> {
    if !matches!(tokens.last().map(|token| &token.kind), Some(TokenKind::Eof)) {
        return Err("token stream must end with EOF");
    }
    let mut previous = 0;
    for (index, token) in tokens.iter().enumerate() {
        let span = token.span;
        if span.file != file
            || span.start < previous
            || span.start > span.end
            || source.get(span.start as usize..span.end as usize).is_none()
        {
            return Err("token span is outside its source or out of order");
        }
        if matches!(token.kind, TokenKind::Eof) && index != tokens.len() - 1 {
            return Err("tokens follow EOF");
        }
        if let Some(doc) = &token.leading_doc {
            let span = doc.span;
            if span.file != file
                || span.start > span.end
                || span.end > token.span.start
                || source.get(span.start as usize..span.end as usize) != Some(doc.text.as_str())
                || !doc.text.starts_with("/**")
                || !doc.text.ends_with("*/")
            {
                return Err("documentation metadata does not match its source");
            }
        }
        previous = span.start;
    }
    Ok(())
}

pub(crate) struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    split_type_tokens: Vec<(usize, Token)>,
    file: FileId,
    pos: usize,
    ast: Ast,
    diagnostics: Vec<Diagnostic>,
    /// Zero at top level; used to reject `import` inside nested blocks.
    block_depth: u32,
    /// Nonzero while parsing a class method or constructor body; gates `this`/`super`.
    class_member_body_depth: u32,
    function_expression_body_depth: u32,
    /// True inside an object literal's shorthand method, where TypeScript has a
    /// `this` and Submilli doesn't.
    in_function_declaration: bool,
    recursion_depth: usize,
    recursion_limit_span: Option<Span>,
    /// Set by a class member that reported its error after reading its whole
    /// body (a method missing its return type): the class loop takes it and
    /// continues at the next member instead of abandoning the class.
    resume_at_next_member: bool,
    /// End offset of the type in the most recent `x as T`. A statement ending there
    /// may end at a line break, since the type stops at one (see
    /// [`Parser::at_statement_end`]).
    last_as_type_end: Option<u32>,
    /// See [`Parser::take_trailing_declarators`].
    trailing_declarators: Vec<StmtId>,
    eof: Token,
    fatal: Option<CompilerFailure>,
}

impl<'a> Parser<'a> {
    fn span(&self, start: u32, end: u32) -> Span {
        Span {
            file: self.file,
            start,
            end,
        }
    }

    fn type_name(&mut self, span: Span) -> Option<Ident> {
        match span.text(self.source, self.file) {
            Ok(name) => Some(Ident {
                name: name.to_string(),
                span,
            }),
            Err(error) => {
                self.fatal = Some(error.into_compiler_failure(CompilerStage::Parse));
                None
            }
        }
    }

    fn parse_program(&mut self) {
        while !self.is_at_eof() {
            if self.fatal.is_some() || self.error_count() >= MAX_ERRORS {
                break;
            }
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            let pos_before = self.pos;
            if let Some(id) = self.parse_statement() {
                self.ast.top_level.push(id);
                let trailing = self.take_trailing_declarators();
                self.ast.top_level.extend(trailing);
            } else {
                if self.fatal.is_some() {
                    break;
                }
                // A failed statement that moved and stopped at the start of a
                // top-level item leaves that item to be parsed, for example after a
                // class whose last method body took its `}`. Recovering would skip
                // `class`, `type`, `interface`, `enum` or `import`.
                if self.pos != pos_before && self.peek_starts_top_level_item() {
                    continue;
                }
                self.recover();
                if self.pos != pos_before && matches!(self.peek().kind, TokenKind::RightBrace) {
                    self.advance();
                    continue;
                }
                // Forward-progress guarantee: advance if recover didn't move.
                if self.pos == pos_before && !self.is_at_eof() {
                    self.advance();
                }
            }
        }
    }

    fn parse_statement(&mut self) -> Option<StmtId> {
        self.trailing_declarators.clear();
        self.with_recursion_limit(Self::parse_statement_inner)
    }

    fn parse_statement_inner(&mut self) -> Option<StmtId> {
        self.reject_async_modifier();
        match self.peek().kind {
            TokenKind::Let => self.parse_let_or_const(false),
            TokenKind::Const => self.parse_let_or_const(true),
            TokenKind::Function => self.parse_function_decl(),
            TokenKind::Class => self.parse_class_decl(),
            TokenKind::Interface => self.parse_interface_decl(),
            TokenKind::Enum => self.parse_enum_decl(),
            TokenKind::Identifier if self.at_type_alias_head() => self.parse_type_alias_decl(),
            TokenKind::Export => self.parse_export(),
            TokenKind::Import => self.parse_import_decl(),
            TokenKind::If => self.parse_if(),
            TokenKind::While => self.parse_while(),
            TokenKind::Do => self.parse_do_while(),
            TokenKind::For => self.parse_for(),
            TokenKind::Switch => self.parse_switch(),
            TokenKind::Break => self.parse_break(),
            TokenKind::Continue => self.parse_continue(),
            TokenKind::Return => self.parse_return(),
            TokenKind::Throw => self.parse_throw(),
            TokenKind::Try => self.parse_try(),
            TokenKind::LeftBrace => self.parse_block(),
            _ => self.parse_expression_statement(),
        }
    }

    fn parse_expression_statement(&mut self) -> Option<StmtId> {
        let expr_id = self.parse_expression()?;
        let expr_span = parse_arena_result(self.ast.try_expr(expr_id), &mut self.fatal)?.span;
        if !self.at_statement_end() {
            let what = if matches!(
                parse_arena_result(self.ast.try_expr(expr_id), &mut self.fatal)?.kind,
                ExprKind::Assign { .. }
            ) {
                "assignment"
            } else {
                "expression"
            };
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec![format!("end {what} with `;`")],
            );
            return None;
        }
        let end = self.finish_statement();
        let span = self.span(expr_span.start, end);
        let kind = self.statement_kind_for(expr_id)?;
        parse_arena_result(self.ast.try_push_stmt(Stmt { kind, span }), &mut self.fatal)
    }

    /// An assignment in statement position becomes an assignment statement;
    /// only one used as a value stays an `ExprKind::Assign`.
    fn statement_kind_for(&mut self, expr_id: ExprId) -> Option<StmtKind> {
        let ExprKind::Assign {
            target,
            op,
            op_span,
            value,
        } = parse_arena_result(self.ast.try_expr(expr_id), &mut self.fatal)?
            .kind
            .clone()
        else {
            return Some(StmtKind::Expr(expr_id));
        };
        Some(
            match (
                parse_arena_result(self.ast.try_expr(target), &mut self.fatal)?
                    .kind
                    .clone(),
                op,
            ) {
                (ExprKind::Identifier(target), None) => StmtKind::Assign { target, value },
                (ExprKind::Identifier(target), Some(op)) => StmtKind::CompoundAssign {
                    target,
                    op,
                    op_span,
                    value,
                },
                (ExprKind::FieldAccess { receiver, name }, None) => StmtKind::AssignField {
                    receiver,
                    field_name: name,
                    value,
                },
                (ExprKind::FieldAccess { receiver, name }, Some(op)) => {
                    StmtKind::CompoundAssignField {
                        receiver,
                        field_name: name,
                        op,
                        op_span,
                        value,
                    }
                }
                (ExprKind::IndexAccess { receiver, index }, None) => StmtKind::AssignIndex {
                    receiver,
                    index,
                    value,
                },
                (ExprKind::IndexAccess { receiver, index }, Some(op)) => {
                    StmtKind::CompoundAssignIndex {
                        receiver,
                        index,
                        op,
                        op_span,
                        value,
                    }
                }
                _ => return self.invariant_failure("invalid assignment target"),
            },
        )
    }

    /// Parses `let`/`const` with one or more comma-separated declarators. Each
    /// declarator becomes its own statement, in source order; the first is
    /// returned and the rest wait in `trailing_declarators` for the caller to
    /// place after it.
    fn parse_let_or_const(&mut self, is_const: bool) -> Option<StmtId> {
        let mut doc = self.take_leading_doc();
        let kw = self.advance();

        let mut declarators = Vec::new();
        let mut start = kw.span.start;
        loop {
            let Some(kind) = self.parse_declarator(is_const, doc.take()) else {
                self.discard_detached_patterns(&declarators);
                return None;
            };
            if !matches!(self.peek().kind, TokenKind::Comma) {
                if !self.at_statement_end() {
                    self.error_at_peek_with_help(
                        ts::token_expected(";"),
                        vec!["a declaration ends with `;`: `const name: T = value;`".to_string()],
                    );
                    self.discard_detached_patterns(&declarators);
                    return None;
                }
                let end = self.finish_statement();
                declarators.push(self.push_declarator(kind, start, end)?);
                break;
            }
            let end = self.prev_token_end();
            declarators.push(self.push_declarator(kind, start, end)?);
            self.advance();
            start = self.peek().span.start;
        }

        let first = declarators.remove(0);
        self.trailing_declarators = declarators;
        Some(first)
    }

    fn push_declarator(&mut self, kind: StmtKind, start: u32, end: u32) -> Option<StmtId> {
        let span = self.span(start, end);
        parse_arena_result(self.ast.try_push_stmt(Stmt { kind, span }), &mut self.fatal)
    }

    /// The declarators after the first of the declaration `parse_statement` just
    /// returned. Every caller of `parse_statement` takes them, so none can
    /// attach to a later statement.
    fn take_trailing_declarators(&mut self) -> Vec<StmtId> {
        std::mem::take(&mut self.trailing_declarators)
    }

    /// One declarator: a name or pattern, an optional annotation, and its initializer.
    fn parse_declarator(
        &mut self,
        is_const: bool,
        doc: Option<crate::DocComment>,
    ) -> Option<StmtKind> {
        let binding = match self.peek().kind {
            TokenKind::LeftBrace | TokenKind::LeftBracket => Some(self.parse_binding()?),
            _ => None,
        };

        let name = if binding.is_none() {
            let name_tok = self.expect_binding_identifier(
                ts::variable_declaration_expected,
                "name the variable after `let` or `const`: `const name = value;`",
            )?;
            Some(self.ident_from_token(&name_tok))
        } else {
            None
        };

        let ty = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            Some(self.parse_type_annotation()?)
        } else {
            None
        };

        let implicit =
            !is_const && matches!(self.peek().kind, TokenKind::Semicolon | TokenKind::Comma);
        let value = if let (true, Some(name)) = (implicit, &name) {
            // `let x: T;` starts as `undefined`; the typechecker requires `T` to allow it.
            let value = parse_arena_result(
                self.ast.try_push_expr(Expr {
                    kind: ExprKind::Identifier(Ident {
                        name: "undefined".to_string(),
                        span: name.span,
                    }),
                    span: name.span,
                }),
                &mut self.fatal,
            )?;
            self.ast.implicit_initializers.insert(value);
            self.ast.synthetic_undefined.insert(value);
            value
        } else {
            if !matches!(self.peek().kind, TokenKind::Equals) {
                let keyword = if is_const { "const" } else { "let" };
                let message = if binding.is_some() {
                    ts::destructuring_needs_initializer()
                } else {
                    ts::declaration_needs_initializer(keyword)
                };
                let mut help = vec![format!("give it a value: `{keyword} name: T = value;`")];
                if !is_const && binding.is_none() {
                    help.push(
                        "or declare one that starts empty: `let name: T | undefined;`".to_string(),
                    );
                }
                self.error_at_peek_with_help(message, help);
                return None;
            }
            self.advance();
            self.parse_expression()?
        };

        Some(match (binding, name) {
            (Some(binding), _) => {
                if is_const {
                    StmtKind::ConstPattern {
                        binding,
                        ty,
                        value,
                        doc,
                    }
                } else {
                    StmtKind::LetPattern {
                        binding,
                        ty,
                        value,
                        doc,
                    }
                }
            }
            (None, Some(name)) => {
                if is_const {
                    StmtKind::Const {
                        name,
                        ty,
                        value,
                        doc,
                    }
                } else {
                    StmtKind::Let {
                        name,
                        ty,
                        value,
                        doc,
                    }
                }
            }
            (None, None) => return self.invariant_failure("either binding or name must be Some"),
        })
    }

    // One level only; nested patterns are rejected.
    fn parse_binding(&mut self) -> Option<Binding> {
        match self.peek().kind {
            TokenKind::LeftBrace => self.parse_object_binding(),
            TokenKind::LeftBracket => self.parse_array_binding(),
            _ => {
                self.error_at_peek_with_help(
                    ts::variable_declaration_expected(),
                    vec![
                        "a destructuring pattern starts with `{` or `[`: `const { name } = \
                         object;`, `const [first] = items;`"
                            .to_string(),
                    ],
                );
                None
            }
        }
    }

    fn parse_object_binding(&mut self) -> Option<Binding> {
        let open = self.advance();
        let mut fields: Vec<ObjectPatternField> = Vec::new();
        let mut rest: Option<Ident> = None;

        if matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek("empty object destructuring pattern");
            return None;
        }

        loop {
            if matches!(self.peek().kind, TokenKind::DotDotDot) {
                let dots = self.advance();
                let name_tok = self.expect_binding_identifier(
                    ts::identifier_expected,
                    "name the rest element after `...`: `...rest`",
                )?;
                let name = self.ident_from_token(&name_tok);
                if !matches!(self.peek().kind, TokenKind::RightBrace) {
                    self.error_at_peek_with_help(
                        ts::rest_element_must_be_last(),
                        vec!["move `...` after every other binding".to_string()],
                    );
                    return None;
                }
                rest = Some(Ident {
                    name: name.name,
                    span: self.span(dots.span.start, name.span.end),
                });
                break;
            }

            let source_tok = self.expect_property_name(
                ts::property_pattern_expected,
                "write the name of a field: `const { name, other: alias } = object;`",
            )?;
            let source = self.ident_from_token(&source_tok);
            let field_span_start = source.span.start;

            let (local, field_end) = if matches!(self.peek().kind, TokenKind::Colon) {
                self.advance();
                match self.peek().kind {
                    TokenKind::LeftBrace | TokenKind::LeftBracket => {
                        self.error_at_peek_with_help(
                                "nested destructuring is not supported",
                                vec![
                                    "destructure once and access nested fields explicitly: const { a } = obj; const inner = a.b;"
                                        .to_string(),
                                ],
                            );
                        return None;
                    }
                    _ => {
                        let local_tok = self.expect_binding_identifier(
                            ts::identifier_expected,
                            "name the binding after `:`: `const { name: alias } = object;`",
                        )?;
                        let local = self.ident_from_token(&local_tok);
                        let end = local.span.end;
                        (local, end)
                    }
                }
            } else {
                if !matches!(source_tok.kind, TokenKind::Identifier) {
                    self.error_at_peek_with_help(
                        ts::token_expected(":"),
                        vec![
                            "a pattern that reads a keyword field names a binding for it: \
                             `const { default: value } = object;`"
                                .to_string(),
                        ],
                    );
                    return None;
                }
                self.reject_strict_mode_reserved_word(&source_tok);
                self.reject_eval_or_arguments(source_tok.span);
                let end = source.span.end;
                (source.clone(), end)
            };

            let default = if matches!(self.peek().kind, TokenKind::Equals) {
                self.advance();
                Some(self.parse_expression()?)
            } else {
                None
            };
            let field_end = match default {
                Some(value) => {
                    parse_arena_result(self.ast.try_expr(value), &mut self.fatal)?
                        .span
                        .end
                }
                None => field_end,
            };

            fields.push(ObjectPatternField {
                source,
                local,
                default,
                span: self.span(field_span_start, field_end),
            });

            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                    if matches!(self.peek().kind, TokenKind::RightBrace) {
                        break;
                    }
                }
                TokenKind::RightBrace => break,
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![
                            "write `,` or `}` here: a pattern is written `const { name, other: \
                             alias } = value;`"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec![
                    "an object pattern ends with `}`: `const { name, other: alias } = value;`"
                        .to_string(),
                ],
            );
            return None;
        }
        let close = self.advance();

        Some(Binding::Object {
            fields,
            rest,
            span: self.span(open.span.start, close.span.end),
        })
    }

    fn parse_array_binding(&mut self) -> Option<Binding> {
        let open = self.advance();
        let mut elems: Vec<Option<Ident>> = Vec::new();
        let mut defaults = Vec::new();
        let mut rest: Option<Ident> = None;

        if matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek("empty array destructuring pattern");
            return None;
        }

        loop {
            match self.peek().kind {
                TokenKind::Comma => {
                    elems.push(None);
                    defaults.push(None);
                    self.advance();
                    if matches!(self.peek().kind, TokenKind::RightBracket) {
                        break;
                    }
                    continue;
                }
                TokenKind::RightBracket => break,
                TokenKind::DotDotDot => {
                    let dots = self.advance();
                    let name_tok = self.expect_binding_identifier(
                        ts::identifier_expected,
                        "name the rest element after `...`: `...rest`",
                    )?;
                    let name = self.ident_from_token(&name_tok);
                    if !matches!(self.peek().kind, TokenKind::RightBracket) {
                        self.error_at_peek_with_help(
                            ts::rest_element_must_be_last(),
                            vec!["move `...` after every other binding".to_string()],
                        );
                        return None;
                    }
                    rest = Some(Ident {
                        name: name.name,
                        span: self.span(dots.span.start, name.span.end),
                    });
                    break;
                }
                TokenKind::LeftBrace | TokenKind::LeftBracket => {
                    self.error_at_peek_with_help(
                        "nested destructuring is not supported",
                        vec![
                            "destructure once and access nested elements explicitly: const [a] = arr; const inner = a[0];"
                                .to_string(),
                        ],
                    );
                    return None;
                }
                _ => {
                    let name_tok = self.expect_binding_identifier(
                        ts::array_pattern_expected,
                        "name the element: `const [first, second] = items;`",
                    )?;
                    let name = self.ident_from_token(&name_tok);

                    let default = if matches!(self.peek().kind, TokenKind::Equals) {
                        self.advance();
                        Some(self.parse_expression()?)
                    } else {
                        None
                    };
                    defaults.push(default);
                    elems.push(Some(name));

                    match self.peek().kind {
                        TokenKind::Comma => {
                            self.advance();
                            if matches!(self.peek().kind, TokenKind::RightBracket) {
                                break;
                            }
                        }
                        TokenKind::RightBracket => break,
                        _ => {
                            self.error_at_peek_with_help(
                                ts::token_expected(","),
                                vec![
                                    "write `,` or `]` here: an array pattern is written `const \
                                     [first, second] = items;`"
                                        .to_string(),
                                ],
                            );
                            return None;
                        }
                    }
                }
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek_with_help(
                ts::token_expected("]"),
                vec![
                    "an array pattern ends with `]`: `const [first, second] = items;`".to_string(),
                ],
            );
            return None;
        }
        let close = self.advance();

        Some(Binding::Array {
            elems,
            defaults,
            rest,
            span: self.span(open.span.start, close.span.end),
        })
    }

    fn parse_function_decl(&mut self) -> Option<StmtId> {
        let doc = self.take_leading_doc();
        let kw = self.advance();

        let name_tok = self.expect_binding_identifier(
            ts::identifier_expected,
            "name the function: `function name(a: A): R { … }`",
        )?;
        let name = self.ident_from_token(&name_tok);
        let is_main = self.block_depth == 0 && name.name == "main";
        let decl = self.parse_function_decl_after_name(doc, kw, name);
        if decl.is_none() && is_main {
            self.ast.unparsed_main = true;
        }
        decl
    }

    fn parse_function_decl_after_name(
        &mut self,
        doc: Option<crate::DocComment>,
        kw: Token,
        name: Ident,
    ) -> Option<StmtId> {
        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };

        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a function is written `function name(a: A, b: B): R { … }`".to_string()],
            );
            return None;
        }
        self.advance();

        let params = self.parse_param_list(false)?;
        self.advance(); // `)` — parse_param_list left us on it

        if !matches!(self.peek().kind, TokenKind::Colon) {
            self.error_at_peek_with_help(
                "expected `:` and return type",
                vec![format!(
                    "write the return type: `function {}(…): T {{ … }}`, with `void` when it returns nothing",
                    name.name
                )],
            );
            // Read the body anyway, so its own errors are reported and recovery
            // does not resume inside it and misread its closing `}`.
            if matches!(self.peek().kind, TokenKind::LeftBrace) {
                let _ = self.parse_outer_this_boundary(true, Self::parse_block);
            }
            return None;
        }
        self.advance();
        let (return_type, type_predicate) =
            self.parse_predicate_or_return_type(TypePos::Anywhere)?;

        // A declaration nested in a method has no receiver of its own, and
        // must not see the method's.
        let body = self.parse_outer_this_boundary(true, Self::parse_block)?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Function {
                    name,
                    generics,
                    params,
                    return_type,
                    type_predicate,
                    body,
                    doc,
                },
                span: self.span(kw.span.start, body_end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_class_decl(&mut self) -> Option<StmtId> {
        let doc = self.take_leading_doc();
        let kw = self.advance();
        // Classes are collected from the module's top level only; a nested one
        // would otherwise be dropped unchecked.
        if self.block_depth > 0 {
            self.error_at_with_help(
                kw.span,
                "a `class` must be declared at the top level of the module",
                vec!["move this `class` outside any block or function body".to_string()],
            );
        }
        let name = self.parse_type_decl_name("class")?;

        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };

        let extends = if matches!(self.peek().kind, TokenKind::Extends) {
            self.advance();
            Some(self.parse_type_annotation()?)
        } else {
            None
        };

        let mut implements: Vec<crate::TypeAnnotation> = Vec::new();
        if matches!(self.peek().kind, TokenKind::Implements) {
            self.advance();
            loop {
                implements.push(self.parse_type_annotation()?);
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                    continue;
                }
                break;
            }
        }

        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec![
                    "a class body follows the class header: `class Name { field: T = value; \
                     method(a: A): R { … } }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let mut members: Vec<crate::ClassMember> = Vec::new();
        let mut member_failed = false;
        // After a failed member, a body missing its own `}` may have taken the
        // class's: a declaration or import there is the next top-level item, not a
        // member, so the class stops and reports the missing `}`.
        while !matches!(self.peek().kind, TokenKind::RightBrace | TokenKind::Eof)
            && !(member_failed && self.peek_starts_top_level_item())
        {
            // Stray `;` between members is accepted (TS allows it).
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            match self.parse_class_member() {
                Some(member) => members.push(member),
                None if std::mem::take(&mut self.resume_at_next_member) => member_failed = true,
                None => return None,
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec!["a class ends with `}`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        if member_failed {
            return None;
        }

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::ClassDecl {
                    name,
                    generics,
                    extends,
                    implements,
                    members,
                    doc,
                },
                span: self.span(kw.span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_class_member(&mut self) -> Option<crate::ClassMember> {
        let doc = self.take_leading_doc();
        let member_start = self.peek().span.start;

        // Excluded modifiers — reject before anything else, naming the fix.
        if self.peek_identifier_text_is("protected") {
            let tok = self.advance();
            self.error_at_with_help(
                tok.span,
                "`protected` is not supported",
                vec!["use `private` or `public`".to_string()],
            );
            return None;
        }
        if self.peek_identifier_text_is("abstract") {
            let tok = self.advance();
            self.error_at_with_help(
                tok.span,
                "abstract classes are not supported",
                vec!["provide a concrete implementation instead of `abstract`".to_string()],
            );
            return None;
        }

        let modifiers = self.parse_class_modifiers();
        self.reject_async_member_modifier();

        // Getter/setter: `get`/`set` <name> ( … ). A member literally named `get`/`set`
        // (followed directly by `(`) is an ordinary method and stays accepted.
        for (kw, kind) in [
            ("get", crate::AccessorKind::Get),
            ("set", crate::AccessorKind::Set),
        ] {
            if self.peek_identifier_text_is(kw)
                && is_property_name(&self.peek_at(1).kind)
                && matches!(self.peek_at(2).kind, TokenKind::LeftParen)
            {
                if let Some(span) = modifiers.readonly {
                    self.reject_readonly_modifier(span);
                }
                if let Some(span) = modifiers.static_span {
                    self.error_at_with_help(
                        span,
                        "static accessors are not supported",
                        vec!["use a static method: `static name(): T { … }`".to_string()],
                    );
                    return None;
                }
                return self.parse_accessor(member_start, modifiers, kind, doc);
            }
        }

        // Constructor. A quoted `"constructor"` is the constructor too, as in
        // JavaScript; a computed `["constructor"]` would be a method, but
        // computed member names are not supported.
        if self.peek_names_constructor() && matches!(self.peek_at(1).kind, TokenKind::LeftParen) {
            if let Some(span) = modifiers.static_span {
                self.error_at_with_help(
                    span,
                    ts::modifier_on_constructor("static"),
                    vec![
                        "remove `static` — the constructor already belongs to the class, not \
                         instances"
                            .to_string(),
                    ],
                );
                return None;
            }
            if let Some(span) = modifiers.readonly {
                self.error_at_with_help(
                    span,
                    ts::modifier_on_constructor("readonly"),
                    vec!["remove `readonly`; it applies to fields".to_string()],
                );
                return None;
            }
            return self.parse_constructor(member_start, modifiers.visibility, doc);
        }

        let name = self.expect_property_ident(
            ts::class_member_expected,
            "a class member starts with its name: `name: T = value;` or `method(a: A): R { … }`",
        )?;
        let optional_span = if matches!(self.peek().kind, TokenKind::Question) {
            Some(self.advance().span)
        } else {
            None
        };
        let optional = optional_span.is_some();

        // Method.
        if matches!(self.peek().kind, TokenKind::LessThan | TokenKind::LeftParen) {
            if let Some(span) = modifiers.readonly {
                self.reject_readonly_modifier(span);
            }
            let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
                self.parse_generic_param_list()?
            } else {
                Vec::new()
            };
            if !matches!(self.peek().kind, TokenKind::LeftParen) {
                self.error_at_peek_with_help(
                    ts::token_expected("("),
                    vec!["a method is written `name(a: A): R { … }`".to_string()],
                );
                return None;
            }
            self.advance();
            let params = self.parse_class_member_params(false)?;
            self.advance(); // `)` — parse_param_list left us on it
            if !matches!(self.peek().kind, TokenKind::Colon) {
                self.error_at_peek_with_help(
                    "expected `:` and return type",
                    vec![format!(
                        "write the return type: `{}(…): T {{ … }}`, with `void` when it returns nothing",
                        name.name
                    )],
                );
                // As for a function: read the body so recovery resumes after it.
                if matches!(self.peek().kind, TokenKind::LeftBrace)
                    && self.parse_class_member_body().is_some()
                {
                    self.resume_at_next_member = true;
                }
                return None;
            }
            self.advance();
            let return_type = self.parse_type_annotation()?;
            if self.at_inserted_semicolon() && matches!(self.peek_at(1).kind, TokenKind::LeftBrace)
            {
                self.advance();
            }
            if optional
                && matches!(
                    self.peek().kind,
                    TokenKind::Semicolon | TokenKind::RightBrace
                )
            {
                if !generics.is_empty() {
                    self.error_at(
                        name.span,
                        "generic optional method declarations are not supported",
                    );
                    return None;
                }
                let end = if matches!(self.peek().kind, TokenKind::Semicolon) {
                    self.advance().span.end
                } else {
                    return_type.span.end
                };
                let ty = self.method_declaration_type(
                    params,
                    return_type,
                    self.span(name.span.start, end),
                )?;
                return Some(crate::ClassMember::Field {
                    name,
                    modifiers,
                    optional: true,
                    method_signature: true,
                    ty,
                    initializer: None,
                    span: self.span(member_start, end),
                    doc,
                });
            }
            let body = self.parse_class_member_body()?;
            let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
                .span
                .end;
            return Some(crate::ClassMember::Method {
                name,
                optional,
                modifiers,
                generics,
                params,
                return_type,
                body,
                span: self.span(member_start, body_end),
                doc,
            });
        }

        // Field.
        if let Some(span) = optional_span
            && modifiers.static_span.is_some()
        {
            self.error_at_with_help(
                span,
                "a static field cannot be optional",
                vec!["a static field must be initialized; give it a value with `= …`".to_string()],
            );
            return None;
        }
        if !matches!(self.peek().kind, TokenKind::Colon) {
            if matches!(self.peek().kind, TokenKind::Equals) {
                self.error_at_peek_with_help(
                    "class fields require a type annotation",
                    vec!["add `: T` before the initializer, e.g. `name: string = …`".to_string()],
                );
            } else if matches!(self.peek().kind, TokenKind::Bang) {
                self.error_at_peek_with_help(
                    "a definite assignment assertion (`name!: T`) is not supported",
                    vec!["assign the field in the constructor, or give it a value".to_string()],
                );
            } else if matches!(
                self.peek().kind,
                TokenKind::Semicolon | TokenKind::RightBrace
            ) {
                self.error_at_peek_with_help(
                    ts::member_implicitly_any(&name.name, "any"),
                    vec!["write its type: `name: T`".to_string()],
                );
            } else {
                // More of the member follows, such as `override`'s method.
                self.error_at_peek_with_help(
                    "expected `:` and a type for the class field",
                    vec![format!("`{}` is read as the field's name", name.name)],
                );
            }
            return None;
        }
        self.advance();
        let ty = self.parse_type_annotation()?;
        let initializer = if matches!(self.peek().kind, TokenKind::Equals) {
            self.advance();
            // A field initializer may read `this` (the typechecker binds it); gate
            // it like a member body so `this.x` parses.
            self.class_member_body_depth += 1;
            let init = self.parse_expression();
            self.class_member_body_depth -= 1;
            Some(init?)
        } else {
            None
        };
        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["a class field ends with `;`: `name: T = value;`".to_string()],
            );
            return None;
        }
        let semi = self.advance();
        Some(crate::ClassMember::Field {
            name,
            modifiers,
            optional,
            method_signature: false,
            ty,
            initializer,
            span: self.span(member_start, semi.span.end),
            doc,
        })
    }

    fn parse_constructor(
        &mut self,
        member_start: u32,
        visibility: crate::Visibility,
        doc: Option<crate::DocComment>,
    ) -> Option<crate::ClassMember> {
        self.advance(); // `constructor`
        self.advance(); // `(` — guaranteed by the caller
        let params = self.parse_class_member_params(true)?;
        self.advance(); // `)` — parse_param_list left us on it
        if matches!(self.peek().kind, TokenKind::Colon) {
            let colon = self.advance();
            let _ = self.parse_type_annotation();
            self.error_at_with_help(
                colon.span,
                ts::constructor_type_annotation(),
                vec![
                    "drop the `: T` — a constructor always returns the class instance".to_string(),
                ],
            );
        }
        let body = self.parse_class_member_body()?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;
        Some(crate::ClassMember::Constructor {
            visibility,
            params,
            body,
            span: self.span(member_start, body_end),
            doc,
        })
    }

    /// `get name(): T { … }` / `set name(v: T) { … }`. The caller has confirmed the
    /// `get`/`set` keyword, a property name, and a `(` follow.
    fn parse_accessor(
        &mut self,
        member_start: u32,
        modifiers: crate::ClassModifiers,
        kind: crate::AccessorKind,
        doc: Option<crate::DocComment>,
    ) -> Option<crate::ClassMember> {
        self.advance(); // `get` / `set`
        let name = self.expect_property_ident(
            ts::identifier_expected,
            "name the accessor: `get name(): T { … }` or `set name(value: T) { … }`",
        )?;
        self.advance(); // `(` — guaranteed by the caller
        let mut params = self.parse_class_member_params(false)?;
        self.advance(); // `)`
        let param = match kind {
            crate::AccessorKind::Get => {
                if !params.is_empty() {
                    self.error_at_with_help(
                        name.span,
                        ts::getter_parameters(),
                        vec![
                            "remove the parameters: a getter is read as a field, with no \
                             arguments; what needs an argument is a method"
                                .to_string(),
                        ],
                    );
                }
                None
            }
            crate::AccessorKind::Set => {
                if params.len() != 1 {
                    self.error_at_with_help(
                        name.span,
                        ts::setter_needs_one_parameter(),
                        vec![
                            "give the setter one parameter, the value assigned: `set \
                             name(value: T) { … }`"
                                .to_string(),
                        ],
                    );
                    return None;
                }
                let param = params.remove(0);
                // An assignment always passes the value, so a setter's parameter
                // can't be omitted or collect several.
                if param.rest {
                    self.error_at_with_help(
                        param.name.span,
                        ts::setter_rest_parameter(),
                        vec![
                            "remove the `...`: an assignment passes the setter one value"
                                .to_string(),
                        ],
                    );
                } else if param.default.is_some() {
                    self.error_at_with_help(
                        name.span,
                        ts::setter_parameter_initializer(),
                        vec![
                            "remove the default value: an assignment always passes the setter \
                             a value"
                                .to_string(),
                        ],
                    );
                } else if param.optional {
                    self.error_at_with_help(
                        param.name.span,
                        ts::setter_optional_parameter(),
                        vec![
                            "remove the `?`: an assignment always passes the setter a value"
                                .to_string(),
                        ],
                    );
                }
                Some(Box::new(param))
            }
        };
        let return_type = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            Some(self.parse_type_annotation()?)
        } else {
            // A getter's type is its return type, which, as for a method, is
            // written rather than inferred. The body still parses, so the
            // rest of the class is checked.
            if kind == crate::AccessorKind::Get {
                self.error_at_peek_with_help(
                    "expected `:` and return type",
                    vec!["get name(): T { … }".to_string()],
                );
            }
            None
        };
        let body = self.parse_class_member_body()?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;
        Some(crate::ClassMember::Accessor {
            name,
            modifiers,
            kind,
            param,
            return_type,
            body,
            span: self.span(member_start, body_end),
            doc,
        })
    }

    /// `public`/`private`/`static`/`readonly`. Duplicate or conflicting modifiers are
    /// diagnosed but parsing continues so the member shape is still recovered.
    /// Visibility must precede `static` and `readonly` (the TypeScript order);
    /// `readonly` is accepted on either side of `static` — no semantic difference
    /// under our subset.
    fn parse_class_modifiers(&mut self) -> crate::ClassModifiers {
        let mut visibility = crate::Visibility::Public;
        let mut visibility_span: Option<Span> = None;
        let mut readonly: Option<Span> = None;
        let mut static_span: Option<Span> = None;
        loop {
            if self.peek_word_is_class_modifier("public")
                || self.peek_word_is_class_modifier("private")
            {
                let (kind, word) = if self.peek_identifier_text_is("private") {
                    (crate::Visibility::Private, "private")
                } else {
                    (crate::Visibility::Public, "public")
                };
                let tok = self.advance();
                if visibility_span.is_some() {
                    self.error_at_with_help(
                        tok.span,
                        ts::accessibility_modifier_repeated(),
                        vec!["keep a single `public` or `private`".to_string()],
                    );
                    continue;
                }
                // TypeScript reports one misplaced modifier per member; `static` is
                // named first when both precede.
                let preceding = static_span
                    .map(|_| "static")
                    .or(readonly.map(|_| "readonly"));
                if let Some(preceding) = preceding {
                    self.error_at_with_help(
                        tok.span,
                        ts::modifier_must_precede(word, preceding),
                        vec![format!("write `{word} {preceding} <name>`")],
                    );
                }
                visibility = kind;
                visibility_span = Some(tok.span);
                continue;
            }
            if self.peek_word_is_class_modifier("static") {
                let tok = self.advance();
                if static_span.is_some() {
                    self.error_at_with_help(
                        tok.span,
                        ts::modifier_repeated("static"),
                        vec!["remove the second `static`".to_string()],
                    );
                } else {
                    static_span = Some(tok.span);
                }
                continue;
            }
            if self.peek_word_is_class_modifier("readonly") {
                let tok = self.advance();
                if readonly.is_some() {
                    self.error_at_with_help(
                        tok.span,
                        ts::modifier_repeated("readonly"),
                        vec!["remove the second `readonly`".to_string()],
                    );
                } else {
                    readonly = Some(tok.span);
                }
                continue;
            }
            break;
        }
        crate::ClassModifiers {
            visibility,
            visibility_span,
            readonly,
            static_span,
        }
    }

    /// A contextual modifier keyword counts as a modifier only when another member token
    /// (the real name, or a further modifier) follows — otherwise the word is the member
    /// name itself (e.g. a field named `private`). Mirrors `eat_readonly_property_modifier`.
    /// As in TypeScript, only `static` may be followed by a line break; in a class body
    /// ASI already ends the member there, but a constructor parameter list has no ASI.
    fn peek_word_is_class_modifier(&self, word: &str) -> bool {
        if !self.peek_identifier_text_is(word) {
            return false;
        }
        if word != "static" && self.line_break_after_peek() {
            return false;
        }
        let next = &self.peek_at(1).kind;
        is_property_name(next) || matches!(next, TokenKind::StringLiteral(_))
    }

    fn parse_class_member_params(
        &mut self,
        allow_param_properties: bool,
    ) -> Option<Vec<ParamDecl>> {
        let saved = self.class_member_body_depth;
        self.class_member_body_depth = 1;
        let params = self.parse_param_list(allow_param_properties);
        self.class_member_body_depth = saved;
        params
    }

    fn parse_class_member_body(&mut self) -> Option<StmtId> {
        self.class_member_body_depth += 1;
        let body = self.parse_block();
        self.class_member_body_depth -= 1;
        body
    }

    fn parse_interface_decl(&mut self) -> Option<StmtId> {
        let doc = self.take_leading_doc();
        let kw = self.advance();
        let name = self.parse_type_decl_name("interface")?;

        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };

        let mut extends = Vec::new();
        if matches!(self.peek().kind, TokenKind::Extends) {
            self.advance();
            loop {
                extends.push(self.parse_type_annotation()?);
                if !matches!(self.peek().kind, TokenKind::Comma) {
                    break;
                }
                self.advance();
            }
        }
        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec![
                    "an interface is written `interface Name { field: T; method(a: A): R; }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let mut members: Vec<crate::InterfaceMember> = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RightBrace | TokenKind::Eof)
            && !self.peek_starts_top_level_item()
        {
            let member_doc = self.take_leading_doc();
            if matches!(self.peek().kind, TokenKind::LeftParen) {
                let open = self.advance();
                let (params, return_type) =
                    self.parse_interface_signature_tail(ts::call_signature_implicit_any_return)?;
                let end = self.finish_interface_member(return_type.span.end)?;
                members.push(crate::InterfaceMember::CallSignature {
                    params,
                    return_type,
                    span: self.span(open.span.start, end),
                    doc: member_doc,
                });
                continue;
            }
            if self.peek_is_construct_signature() {
                let keyword = self.advance();
                let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
                    self.parse_generic_param_list()?
                } else {
                    Vec::new()
                };
                if !matches!(self.peek().kind, TokenKind::LeftParen) {
                    self.error_at_peek_with_help(
                        ts::token_expected("("),
                        vec!["a construct signature is written `new <T>(a: A): R;`".to_string()],
                    );
                    return None;
                }
                self.advance();
                let (params, return_type) = self
                    .parse_interface_signature_tail(ts::construct_signature_implicit_any_return)?;
                let end = self.finish_interface_member(return_type.span.end)?;
                members.push(crate::InterfaceMember::ConstructSignature {
                    generics,
                    params,
                    return_type,
                    span: self.span(keyword.span.start, end),
                    doc: member_doc,
                });
                continue;
            }
            if matches!(self.peek().kind, TokenKind::LessThan) {
                self.error_at_peek("generic call signatures are not yet supported");
                return None;
            }
            let member_start = self.peek().span.start;
            let readonly = self.eat_readonly_property_modifier();
            if self.peek_is_parameterless_index_signature() {
                self.skip_parameterless_index_signature(member_start)?;
                self.finish_interface_member(self.prev_token_end())?;
                continue;
            }
            if matches!(self.peek().kind, TokenKind::LeftBracket) {
                let signature = self.parse_index_signature(readonly)?;
                self.finish_interface_member(signature.span.end)?;
                members.push(crate::InterfaceMember::IndexSignature(signature));
                continue;
            }
            let member_name = self.expect_property_ident(
                ts::property_or_signature_expected,
                "an interface member is written `name: T;`, `name?: T;` or `method(a: A): R;`",
            )?;
            let optional = matches!(self.peek().kind, TokenKind::Question);
            if optional {
                self.advance();
            }
            if matches!(self.peek().kind, TokenKind::Colon) {
                self.advance();
                let ty = self.parse_type_annotation()?;
                let end = self.finish_interface_member(ty.span.end)?;
                let span = self.span(member_name.span.start, end);
                members.push(crate::InterfaceMember::Property {
                    name: member_name,
                    ty,
                    optional,
                    readonly,
                    span,
                    doc: member_doc,
                });
                continue;
            }
            if readonly {
                self.reject_readonly_modifier(self.readonly_modifier_span(member_start));
            }
            let m_generics = if matches!(self.peek().kind, TokenKind::LessThan) {
                self.parse_generic_param_list()?
            } else {
                Vec::new()
            };
            if !matches!(self.peek().kind, TokenKind::LeftParen) {
                self.error_at_peek(
                    "expected `(` to start a method signature or `:` to start a property",
                );
                return None;
            }
            self.advance();
            let params = self.parse_param_list(false)?;
            self.advance();
            if !matches!(self.peek().kind, TokenKind::Colon) {
                self.error_at_peek_with_help(
                    ts::implicit_any_return(&member_name.name, "any"),
                    vec![format!(
                        "write the return type: `{}(…): T;`, with `void` when it returns nothing",
                        member_name.name
                    )],
                );
                return None;
            }
            self.advance();
            let return_type = self.parse_type_annotation()?;
            let end = self.finish_interface_member(return_type.span.end)?;
            let span = self.span(member_name.span.start, end);
            if optional {
                if !m_generics.is_empty() {
                    self.error_at(
                        member_name.span,
                        "generic optional method declarations are not supported",
                    );
                    return None;
                }
                let ty = self.method_declaration_type(params, return_type, span)?;
                members.push(crate::InterfaceMember::Property {
                    name: member_name,
                    ty,
                    optional: true,
                    readonly,
                    span,
                    doc: member_doc,
                });
            } else {
                members.push(crate::InterfaceMember::Method {
                    name: member_name,
                    optional,
                    generics: m_generics,
                    params,
                    return_type,
                    span,
                    doc: member_doc,
                });
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec!["an interface ends with `}`".to_string()],
            );
            return None;
        }
        let close = self.advance();

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::InterfaceDecl {
                    name,
                    generics,
                    extends,
                    members,
                    doc,
                },
                span: self.span(kw.span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn method_declaration_type(
        &mut self,
        params: Vec<ParamDecl>,
        return_type: TypeAnnotation,
        span: Span,
    ) -> Option<TypeAnnotation> {
        let mut fields = Vec::new();
        for param in params {
            if param.pattern.is_some() || param.default.is_some() {
                self.error_at_with_help(
                    param.name.span,
                    ts::parameter_initializer_outside_implementation(),
                    vec![
                        "remove the default value or the pattern: a method declaration has no \
                         body, so it gives each parameter a name and a type"
                            .to_string(),
                    ],
                );
                return None;
            }
            let Some(ty) = param.ty else {
                return self.invariant_failure("method parameter annotation was not retained");
            };
            fields.push(TypeAnnotationField {
                name: param.name,
                ty,
                optional: param.optional,
                readonly: false,
                rest: param.rest,
                method: false,
            });
        }
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Function {
                generics: Default::default(),
                params: fields,
                return_type: Box::new(return_type),
            },
            span,
        })
    }

    fn finish_interface_member(&mut self, body_end: u32) -> Option<u32> {
        self.finish_type_member(body_end)
    }

    /// Consume the separator after an interface or type-literal member and return
    /// where the member ends. `;` and `,` are interchangeable and the last member's
    /// is optional. A line break also ends a member, as in TypeScript: ASI inserts
    /// `;` there, but keeps some tokens, such as `[` and `(`, attached. `body_end` is
    /// where the member ends when it carries no separator of its own.
    fn finish_type_member(&mut self, body_end: u32) -> Option<u32> {
        match self.peek().kind {
            TokenKind::Semicolon | TokenKind::Comma => Some(self.advance().span.end),
            TokenKind::RightBrace => Some(body_end),
            _ if self.line_break_before_peek() => Some(body_end),
            _ => {
                self.error_at_peek_with_help(
                    ts::token_expected(";"),
                    vec!["end each member with `;` or `,`, and the last one with `}`".to_string()],
                );
                None
            }
        }
    }

    fn parse_type_alias_decl(&mut self) -> Option<StmtId> {
        let doc = self.take_leading_doc();
        let kw = self.advance();
        let name = self.parse_type_decl_name("type alias")?;

        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };

        if !matches!(self.peek().kind, TokenKind::Equals) {
            self.error_at_peek_with_help(
                ts::token_expected("="),
                vec!["a type alias is written `type Name = T;`".to_string()],
            );
            return None;
        }
        self.advance();

        let ty = self.parse_type_annotation()?;

        // ASI keeps a `[` on the next line attached, but the type already ended at
        // the line break (see `parse_type_array_inner`), so the break ends the alias.
        let end = if matches!(self.peek().kind, TokenKind::Semicolon) {
            self.advance().span.end
        } else if self.line_break_before_peek() {
            self.prev_token_end()
        } else {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["a type alias ends with `;`: `type Name = T;`".to_string()],
            );
            return None;
        };

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::TypeAliasDecl {
                    name,
                    generics,
                    ty,
                    doc,
                },
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    // Parser enforces kind-coherence: an enum cannot mix numeric and string initializers.
    fn parse_enum_decl(&mut self) -> Option<StmtId> {
        #[derive(Copy, Clone)]
        enum Kind {
            Number,
            String,
        }
        let doc = self.take_leading_doc();
        let kw = self.advance();
        let name = self.parse_type_decl_name("enum")?;

        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec![
                    "an enum is written `enum Name { First, Second }`, or with values, `First \
                     = \"first\"`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let mut members: Vec<EnumMember> = Vec::new();
        let mut first_explicit: Option<(Kind, Span)> = None;
        while !matches!(self.peek().kind, TokenKind::RightBrace | TokenKind::Eof) {
            // ASI inserts `;` after `,` on a newline — tolerate it so multi-line enums parse.
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            let member_doc = self.take_leading_doc();
            let member_name_tok = self.expect_identifier_name(
                ts::enum_member_expected,
                "an enum is written `enum Name { First, Second }`, or with values, `First = \
                 \"first\"`",
            )?;
            let member_name = self.ident_from_token(&member_name_tok);

            let value = if matches!(self.peek().kind, TokenKind::Equals) {
                self.advance();
                let init = self.parse_enum_initializer()?;
                let (this_kind, this_span) = match &init {
                    EnumInitializer::Number { span, .. } => (Kind::Number, *span),
                    EnumInitializer::String { span, .. } => (Kind::String, *span),
                };
                match first_explicit {
                    None => first_explicit = Some((this_kind, this_span)),
                    Some((prev, _)) => {
                        let mismatched = matches!(
                            (prev, this_kind),
                            (Kind::Number, Kind::String) | (Kind::String, Kind::Number)
                        );
                        if mismatched {
                            self.error_at(
                                this_span,
                                "mixed numeric and string enum members are not allowed",
                            );
                        }
                    }
                }
                Some(init)
            } else {
                None
            };

            let end_span = value
                .as_ref()
                .map_or(member_name.span, super::ast::EnumInitializer::span);
            let member_span = self.span(member_name.span.start, end_span.end);
            members.push(EnumMember {
                name: member_name,
                value,
                span: member_span,
                doc: member_doc,
            });

            match self.peek().kind {
                // ASI supplies the `;` before a closing `}` and after a newline, so an
                // enum body sees one wherever a comma was omitted.
                TokenKind::Comma | TokenKind::Semicolon => {
                    self.advance();
                }
                TokenKind::RightBrace | TokenKind::Eof => {}
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![
                            "write `,` or `}` after an enum member: `enum Name { First, Second }`"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec!["an enum ends with `}`".to_string()],
            );
            return None;
        }
        let close = self.advance();

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::EnumDecl { name, members, doc },
                span: self.span(kw.span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    /// `export` on a top-level declaration. Two forms (multi-file.md §3):
    /// Form 1 marks a declaration (`export function …`) — the declaration is
    /// parsed normally and recorded in `exported_decls`; Form 2 is a re-export
    /// (`export { a, b as c } from "./util";` / `export { x };`) parsed into an
    /// `ExportFrom` node. `export` is top-level only; inside a function body it
    /// is a parse error. `export default` stays rejected.
    fn parse_export(&mut self) -> Option<StmtId> {
        let export_tok = self.advance();
        let export_span = export_tok.span;

        let nested = self.block_depth > 0;
        if nested {
            let is_list = matches!(self.peek().kind, TokenKind::LeftBrace | TokenKind::Star);
            self.error_at_with_help(
                export_span,
                if is_list {
                    ts::export_not_at_top_level()
                } else {
                    ts::modifiers_not_allowed()
                },
                vec!["move this `export` to the top level of the module".to_string()],
            );
            // Fall through to parse the declaration / list anyway so recovery
            // stays in sync, but return None below so it isn't recorded.
        }

        // `export type { … }` — TS's type-only re-export, accepted as a no-op
        // synonym: exports carry both value and type spaces here.
        if self.peek_identifier_text_is("type")
            && matches!(self.peek_at(1).kind, TokenKind::LeftBrace)
        {
            self.advance();
        }

        self.reject_async_modifier();
        let declares = matches!(
            self.peek().kind,
            TokenKind::Function
                | TokenKind::Class
                | TokenKind::Const
                | TokenKind::Let
                | TokenKind::Interface
                | TokenKind::Enum
        ) || self.at_type_alias_head();
        if declares {
            // Carry any doc comment that attached to `export` onto the
            // declaration token so the declaration parser still sees it.
            if export_tok.leading_doc.is_some() && self.peek().leading_doc.is_none() {
                if let Some(token) = self.tokens.get_mut(self.pos) {
                    token.leading_doc = export_tok.leading_doc;
                } else {
                    return self.invariant_failure("export cursor is outside token stream");
                }
            }
            let id = self.parse_statement()?;
            if nested {
                let detached: Vec<StmtId> = std::iter::once(id)
                    .chain(self.take_trailing_declarators())
                    .collect();
                self.discard_detached_patterns(&detached);
                return None;
            }
            // The caller places the trailing declarators; each is exported too.
            for stmt in std::iter::once(id).chain(self.trailing_declarators.clone()) {
                self.ast
                    .exported_decls
                    .push(ExportedDecl { stmt, export_span });
            }
            return Some(id);
        }

        match self.peek().kind {
            TokenKind::LeftBrace => {
                // A doc comment attaches to the `export` keyword, which we've
                // already consumed — carry it onto the re-export node.
                let doc = export_tok
                    .leading_doc
                    .as_ref()
                    .and_then(|raw| self.parse_doc(raw))
                    .or_else(|| self.take_leading_doc());
                self.parse_export_from(export_span, nested, doc)
            }
            TokenKind::Default => {
                self.error_at_peek_with_help(
                    "`export default` is not supported",
                    vec![
                        "default exports are out of scope; drop `default` — a named \
                         `export` marks the declaration visible to sibling modules"
                            .to_string(),
                    ],
                );
                None
            }
            _ => {
                self.error_at_peek_with_help(
                    ts::declaration_or_statement_expected(),
                    vec![
                        "`export` may precede `function`, `class`, `const`, `let`, `type`, \
                         `interface`, or `enum`, or take the form `export { … }`"
                            .to_string(),
                    ],
                );
                None
            }
        }
    }

    /// Parse Form 2 re-export: `export { a, b as c } from "./util";` or the
    /// bare `export { x };`. The leading `export` has already been consumed.
    fn parse_export_from(
        &mut self,
        export_span: Span,
        nested: bool,
        doc: Option<crate::DocComment>,
    ) -> Option<StmtId> {
        let (specs, open_span) = self.parse_specifier_list(SpecifierList::Export)?;
        if specs.is_empty() {
            self.error_at_with_help(
                open_span,
                "empty export specifier list",
                vec!["name what you re-export: `export { name } from \"./util\";`".to_string()],
            );
            return None;
        }

        let source = if self.peek_identifier_text_is("from") {
            self.advance();
            let module_tok = self.peek().clone();
            let module = if let TokenKind::StringLiteral(s) = &module_tok.kind {
                s.clone()
            } else {
                self.error_at_peek_with_help(
                    ts::string_literal_expected(),
                    vec!["name the module in quotes after `from`: `from \"./module\"`".to_string()],
                );
                return None;
            };
            self.advance();
            Some((module, module_tok.span))
        } else {
            None
        };

        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["an export ends with `;`: `export { name } from \"./module\";`".to_string()],
            );
            return None;
        }
        let semi = self.advance();

        if nested {
            return None;
        }

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::ExportFrom { specs, source, doc },
                span: self.span(export_span.start, semi.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_import_decl(&mut self) -> Option<StmtId> {
        let doc = self.take_leading_doc();
        let kw = self.advance();
        let kw_span = kw.span;

        let nested = self.block_depth > 0;
        if nested {
            self.error_at_with_help(
                kw_span,
                ts::import_not_at_top_level(),
                vec!["move this `import` outside any block / function body".to_string()],
            );
            // Continue parsing to consume the whole import so recovery isn't confused.
        }

        let kind = self.parse_import_kind()?;

        if !self.peek_identifier_text_is("from") {
            self.error_at_peek_with_help(
                ts::token_expected("from"),
                vec![
                    "an import is written `import { name, other as alias } from \"package\";`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let module_tok = self.peek().clone();
        let module = if let TokenKind::StringLiteral(s) = &module_tok.kind {
            s.clone()
        } else {
            self.error_at_peek_with_help(
                ts::string_literal_expected(),
                vec!["name the module in quotes after `from`: `from \"package\"`".to_string()],
            );
            return None;
        };
        let module_span = module_tok.span;
        self.advance();

        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["an import ends with `;`: `import { name } from \"package\";`".to_string()],
            );
            return None;
        }
        let semi = self.advance();

        if nested {
            return None;
        }

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Import {
                    module,
                    module_span,
                    kind,
                    doc,
                },
                span: self.span(kw_span.start, semi.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_import_kind(&mut self) -> Option<ImportKind> {
        // `import type …` — TS's type-only import, accepted as a no-op synonym:
        // imports carry both value and type spaces here. `import type from "m"`
        // stays a namespace import named `type`, so `type` is a modifier only
        // when what follows can't be a complete import clause without it.
        if self.peek_identifier_text_is("type")
            && match self.peek_at(1).kind {
                TokenKind::LeftBrace | TokenKind::Star => true,
                TokenKind::Identifier => {
                    !(self.peek_at_is_word(1, "from")
                        && matches!(self.peek_at(2).kind, TokenKind::StringLiteral(_)))
                }
                _ => false,
            }
        {
            self.advance();
        }

        match self.peek().kind {
            TokenKind::LeftBrace => self.parse_named_imports(),
            TokenKind::Identifier => {
                let local_tok = self.advance();
                let local_name = self.ident_from_token(&local_tok);
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                    if !matches!(self.peek().kind, TokenKind::LeftBrace) {
                        self.error_at_peek_with_help(
                            ts::token_expected("{"),
                            vec![
                                "after a namespace import, `,` starts a list of names: `import \
                                 ns, { name } from \"package\";`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    let (specs, _) = self.parse_specifier_list(SpecifierList::Import)?;
                    return Some(ImportKind::NamespaceAndNamed { local_name, specs });
                }
                Some(ImportKind::Namespace { local_name })
            }
            // `import * as ns from "pkg"` — forgiveness synonym for `import ns from "pkg"`.
            // Both are identical since we have no default exports.
            TokenKind::Star => {
                self.advance();
                if !self.peek_identifier_text_is("as") {
                    self.error_at_peek_with_help(
                        ts::token_expected("as"),
                        vec![
                            "name the namespace binding: \
                             `import * as ns from \"pkg\";` (or use the \
                             short form: `import ns from \"pkg\";`)"
                                .to_string(),
                        ],
                    );
                    return None;
                }
                self.advance();
                let local_tok = self.expect_identifier(
                    ts::identifier_expected,
                    "name the namespace after `as`: `import * as ns from \"package\";`",
                )?;
                let local_name = self.ident_from_token(&local_tok);
                Some(ImportKind::Namespace { local_name })
            }
            TokenKind::StringLiteral(_) => {
                self.error_at_peek_with_help(
                    "side-effect-only imports are not supported",
                    vec![
                        "name what you import: `import { name } from \"pkg\";` \
                         or `import ns from \"pkg\";`"
                            .to_string(),
                    ],
                );
                None
            }
            _ => {
                self.error_at_peek_with_help(
                    ts::token_expected("{"),
                    vec![
                        "an import is written `import { name } from \"package\";` or `import * \
                         as ns from \"package\";`"
                            .to_string(),
                    ],
                );
                None
            }
        }
    }

    fn parse_named_imports(&mut self) -> Option<ImportKind> {
        let (specs, open_span) = self.parse_specifier_list(SpecifierList::Import)?;
        if specs.is_empty() {
            self.error_at_with_help(
                open_span,
                "empty import specifier list",
                vec!["name what you import: `import { name } from \"pkg\";`".to_string()],
            );
            return None;
        }
        Some(ImportKind::Named(specs))
    }

    /// Parse a `{ a, b as c }` specifier list shared by `import` and re-`export`.
    /// `list` says whether the specifiers bind local names (an import) and names the
    /// construct in diagnostics. Returns the specifiers, which may be
    /// empty, and the span of the opening brace.
    fn parse_specifier_list(
        &mut self,
        list: SpecifierList,
    ) -> Option<(Vec<ImportSpecifier>, Span)> {
        let what = list.noun();
        let open = self.advance();
        let mut specs: Vec<ImportSpecifier> = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RightBrace | TokenKind::Eof) {
            // Inline type-only modifier (`{ type X }`), accepted as a no-op
            // synonym. `{ type as t }` instead names the binding `type`.
            if self.peek_identifier_text_is("type")
                && matches!(self.peek_at(1).kind, TokenKind::Identifier)
                && !self.peek_at_is_word(1, "as")
            {
                self.advance();
            }
            let imported_tok = self.expect_identifier_name(
                ts::identifier_expected,
                &format!("name {what} specifier: `{{ name, other as alias }}`"),
            )?;
            let imported_name = self.ident_from_token(&imported_tok);

            let binds_local = list == SpecifierList::Import;
            let local_name = if self.peek_identifier_text_is("as") {
                self.advance();
                let local_tok = self.expect_identifier_name(
                    ts::identifier_expected,
                    "write the local name after `as`: `{ name as alias }`",
                )?;
                if binds_local {
                    self.reject_strict_mode_reserved_word(&local_tok);
                }
                self.ident_from_token(&local_tok)
            } else {
                if binds_local {
                    self.reject_strict_mode_reserved_word(&imported_tok);
                }
                imported_name.clone()
            };

            specs.push(ImportSpecifier {
                imported_name,
                local_name,
            });

            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                }
                TokenKind::RightBrace | TokenKind::Eof => {}
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![format!("write `,` or `}}` after {what} specifier")],
                    );
                    return None;
                }
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec![format!("close {what} specifier list with `}}`")],
            );
            return None;
        }
        self.advance();

        Some((specs, open.span))
    }

    fn parse_enum_initializer(&mut self) -> Option<EnumInitializer> {
        let neg = if matches!(self.peek().kind, TokenKind::Minus) {
            Some(self.advance())
        } else {
            None
        };
        let tok = self.advance();
        match &tok.kind {
            TokenKind::NumberLiteral(n) => {
                let value = if neg.is_some() { -n } else { *n };
                // tsc constant-folds enum initializers, which turns `-0` into `0`.
                let value = if value == 0.0 { 0.0 } else { value };
                let start = neg.as_ref().map_or(tok.span.start, |t| t.span.start);
                Some(EnumInitializer::Number {
                    value,
                    span: self.span(start, tok.span.end),
                })
            }
            TokenKind::StringLiteral(s) => {
                if let Some(neg_tok) = &neg {
                    self.error_at(
                        self.span(neg_tok.span.start, tok.span.end),
                        "cannot negate a string enum initializer",
                    );
                    return None;
                }
                Some(EnumInitializer::String {
                    value: s.clone(),
                    span: tok.span,
                })
            }
            _ => {
                let span = neg.map_or(tok.span, |t| self.span(t.span.start, tok.span.end));
                self.error_at_with_help(
                    span,
                    "an enum member's value must be a number or string literal",
                    vec![
                        "give the member a literal value: `First = 1` or `First = \"first\"`"
                            .to_string(),
                    ],
                );
                None
            }
        }
    }

    /// Whether the token at `index` is `operator` (`keyof`, `readonly`) used as a
    /// prefix type operator.
    ///
    /// Both are contextual keywords — valid as ordinary identifiers in TypeScript and
    /// Submilli — so they are only operators when a type follows. A bare type name is
    /// never followed by another type name, so requiring one separates `keyof T` from
    /// a type literally named `keyof`.
    fn is_contextual_type_operator(&self, index: usize, operator: &str) -> bool {
        let Some(tok) = self.tokens.get(index) else {
            return false;
        };
        if !self.token_is_word(tok, operator) {
            return false;
        }
        matches!(
            self.tokens.get(index + 1).map(|t| &t.kind),
            Some(
                TokenKind::Identifier
                    | TokenKind::Void
                    | TokenKind::LeftBrace
                    | TokenKind::LeftParen
                    | TokenKind::LeftBracket
                    | TokenKind::StringLiteral(_)
                    | TokenKind::NumberLiteral(_)
                    | TokenKind::BooleanLiteral(_)
                    | TokenKind::NullLiteral
            )
        )
    }

    /// The lexer already emits shifts as separate `>` tokens. Only `>=`
    /// needs splitting in a type context; keep `=` at the cursor for the caller.
    fn consume_type_close(&mut self) -> Option<Token> {
        if matches!(self.peek().kind, TokenKind::GreaterThan) {
            return Some(self.advance());
        }
        let original = self.peek().clone();
        if !matches!(original.kind, TokenKind::GreaterEquals) {
            return self.invariant_failure("type closing token must start with `>`");
        }
        let middle = original.span.start + 1;
        let close = Token::new(
            TokenKind::GreaterThan,
            self.span(original.span.start, middle),
        );
        let remaining = Token::new(TokenKind::Equals, self.span(middle, original.span.end));
        self.split_type_tokens.push((self.pos, original));
        *self.tokens.get_mut(self.pos)? = remaining;
        Some(close)
    }

    fn restore_type_tokens(&mut self, checkpoint: usize) {
        for (index, original) in self.split_type_tokens.drain(checkpoint..).rev() {
            // Splitting replaces tokens in place; the token vector never shrinks.
            self.tokens[index] = original;
        }
    }

    fn parse_type_argument_list(&mut self) -> Option<(Vec<TypeAnnotation>, u32)> {
        let lt = self.advance();
        if matches!(
            self.peek().kind,
            TokenKind::GreaterThan | TokenKind::GreaterEquals
        ) {
            self.error_at_with_help(
                lt.span,
                ts::type_argument_list_empty(),
                vec!["write the type arguments between `<` and `>`, or remove both".to_string()],
            );
            return None;
        }
        let mut args = Vec::new();
        loop {
            args.push(self.parse_type_annotation()?);
            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                    if matches!(
                        self.peek().kind,
                        TokenKind::GreaterThan | TokenKind::GreaterEquals
                    ) {
                        let gt = self.consume_type_close()?;
                        return Some((args, gt.span.end));
                    }
                }
                TokenKind::GreaterThan | TokenKind::GreaterEquals => {
                    let gt = self.consume_type_close()?;
                    return Some((args, gt.span.end));
                }
                _ => {
                    self.error_at_with_help(
                        lt.span,
                        ts::token_expected(">"),
                        vec![
                            "type arguments are written `Name<A, B>`: write `,` between two \
                             and `>` after the last"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
    }

    /// The name a `class`, `interface`, `type` or `enum` declares, `noun` naming
    /// which. A built-in type's name is reported, as in TypeScript: `class number {}`
    /// would read as the built-in in some positions and the class in others.
    fn parse_type_decl_name(&mut self, noun: &str) -> Option<Ident> {
        let name_tok =
            self.expect_identifier(ts::identifier_expected, &format!("name the {noun} here"))?;
        let name = self.ident_from_token(&name_tok);
        if BUILT_IN_TYPE_NAMES.contains(&name.name.as_str()) {
            self.error_at_with_help(
                name.span,
                match noun {
                    "class" => ts::class_name_reserved(&name.name),
                    "interface" => ts::interface_name_reserved(&name.name),
                    "enum" => ts::enum_name_reserved(&name.name),
                    _ => ts::type_alias_name_reserved(&name.name),
                },
                vec![format!(
                    "rename the {noun}: `{}` is a built-in type",
                    name.name
                )],
            );
        }
        Some(name)
    }

    fn parse_generic_param_list(&mut self) -> Option<Vec<crate::TypeParameterAnnotation>> {
        let lt = self.advance();
        if matches!(
            self.peek().kind,
            TokenKind::GreaterThan | TokenKind::GreaterEquals
        ) {
            self.error_at_with_help(
                lt.span,
                ts::type_parameter_list_empty(),
                vec!["name a type parameter between `<` and `>`, or remove both".to_string()],
            );
            return None;
        }
        let mut generics = Vec::new();
        loop {
            let name_tok = self.expect_identifier(
                ts::type_parameter_expected,
                "type parameters are written `<T, U extends Base>`",
            )?;
            let name = self.ident_from_token(&name_tok);
            let constraint = if matches!(self.peek().kind, TokenKind::Extends) {
                self.advance();
                Some(self.parse_type_annotation()?)
            } else {
                None
            };
            if matches!(self.peek().kind, TokenKind::Equals) {
                let equals = self.advance();
                self.error_at_with_help(equals.span, "generic type parameter defaults are not supported", vec!["remove the default and supply a type argument explicitly when inference cannot determine it".into()]);
                self.parse_type_annotation()?;
            }
            // A duplicate is reported and dropped, as `tsc` drops it: the first
            // parameter keeps the name, and the type arguments count against the
            // parameters that remain.
            if generics
                .iter()
                .any(|g: &crate::TypeParameterAnnotation| g.name == name.name)
            {
                self.error_at_with_help(
                    name.span,
                    ts::duplicate_identifier(&name.name),
                    vec!["give each type parameter its own name".to_string()],
                );
            } else {
                generics.push(crate::TypeParameterAnnotation {
                    ident: name,
                    constraint,
                });
            }
            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                    if matches!(
                        self.peek().kind,
                        TokenKind::GreaterThan | TokenKind::GreaterEquals
                    ) {
                        self.consume_type_close()?;
                        return Some(generics);
                    }
                }
                TokenKind::GreaterThan | TokenKind::GreaterEquals => {
                    self.consume_type_close()?;
                    return Some(generics);
                }
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![
                            "type parameters are written `<T, U extends Base>`: write `,` \
                             between two and `>` after the last"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
    }

    fn parse_param_list(&mut self, allow_param_properties: bool) -> Option<Vec<ParamDecl>> {
        if matches!(self.peek().kind, TokenKind::RightParen) {
            return Some(Vec::new());
        }
        let mut params = Vec::new();
        loop {
            let param = self.parse_param(allow_param_properties)?;
            let is_rest = param.rest;
            params.push(param);
            match self.peek().kind {
                TokenKind::Comma => {
                    if is_rest {
                        let comma = self.advance();
                        self.error_at_with_help(
                            comma.span,
                            ts::rest_parameter_must_be_last(),
                            vec![
                                "move the rest parameter to the end of the list: it takes \
                                 every argument that is left"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    self.advance();
                    if matches!(self.peek().kind, TokenKind::RightParen) {
                        break;
                    }
                }
                TokenKind::RightParen => break,
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![
                            "parameters are written `(a: A, b: B)`: write `,` between two and \
                             `)` after the last"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
        self.check_parameter_order(params.iter().map(ParamOrder::of_param));
        Some(params)
    }

    fn parse_param(&mut self, allow_param_properties: bool) -> Option<ParamDecl> {
        // Parameter properties: `constructor(public x: T)` declares + assigns a
        // field. A modifier keyword counts only when a parameter name follows it
        // (so a param literally named `public`/`readonly` still parses).
        let modifiers = if self.peek_word_is_class_modifier("public")
            || self.peek_word_is_class_modifier("private")
            || self.peek_word_is_class_modifier("readonly")
        {
            let span = self.peek().span;
            let parsed = self.parse_class_modifiers();
            if allow_param_properties {
                Some(parsed)
            } else {
                self.error_at_with_help(
                    span,
                    ts::parameter_property_outside_constructor(),
                    vec![
                        "move the `public`/`private`/`readonly` modifier to a constructor parameter"
                            .to_string(),
                    ],
                );
                None
            }
        } else {
            None
        };

        let rest = if matches!(self.peek().kind, TokenKind::DotDotDot) {
            self.advance();
            true
        } else {
            false
        };
        if modifiers.is_some() && rest {
            self.error_at_peek_with_help(
                ts::parameter_property_rest(),
                vec![
                    "declare the field in the class, and assign it from the rest parameter in \
                     the constructor"
                        .to_string(),
                ],
            );
            return None;
        }

        // Placeholder `name` is the empty identifier at the pattern's span;
        // the pre-infer lowering pass replaces it with a fresh `#pattern_p_N`.
        let (name, pattern) = match self.peek().kind {
            TokenKind::LeftBrace | TokenKind::LeftBracket => {
                if rest {
                    self.error_at_peek("rest parameter cannot be destructured");
                    return None;
                }
                if modifiers.is_some() {
                    self.error_at_peek_with_help(
                        ts::parameter_property_binding_pattern(),
                        vec![
                            "take the parameter by a name, and read its fields in the \
                             constructor's body"
                                .to_string(),
                        ],
                    );
                    return None;
                }
                let binding = self.parse_binding()?;
                let placeholder = Ident {
                    name: String::new(),
                    span: binding.span(),
                };
                (placeholder, Some(binding))
            }
            _ => {
                let name_tok = self.expect_binding_identifier(
                    if rest {
                        ts::identifier_expected
                    } else {
                        ts::parameter_declaration_expected
                    },
                    if rest {
                        "name the rest parameter after `...`: `...rest: T[]`"
                    } else {
                        "parameters are written `(a: A, b: B)`"
                    },
                )?;
                let name = self.ident_from_token(&name_tok);
                (name, None)
            }
        };

        let optional = self.parse_parameter_optional(rest, pattern.is_some())?;
        let ty = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            Some(self.parse_type_annotation()?)
        } else if !rest && matches!(self.peek().kind, TokenKind::Equals) {
            None
        } else {
            if rest {
                self.error_at_peek_with_help(
                    ts::rest_parameter_implicitly_any(&name.name),
                    vec![format!(
                        "write the type of an array: `...{}: T[]`",
                        name.name
                    )],
                );
            } else if let Some(pattern) = &pattern {
                let fact = "a destructured parameter requires a type annotation".to_string();
                self.error_at_peek_with_help(
                    pattern.first_name().map_or(fact, |first| {
                        ts::binding_element_implicitly_any(&first.name, "any")
                    }),
                    vec!["write the type of the whole value: `{ name }: { name: T }`".to_string()],
                );
            } else {
                self.error_at_peek_with_help(
                    ts::parameter_implicitly_any(&name.name, "any"),
                    vec![format!(
                        "write its type, `{0}: T`, or give it a default value, `{0} = value`",
                        name.name
                    )],
                );
            }
            return None;
        };
        let default = self.parse_parameter_default(rest, optional)?;
        Some(ParamDecl {
            name,
            ty,
            default,
            optional,
            pattern,
            rest,
            modifiers,
        })
    }

    fn parse_parameter_optional(&mut self, rest: bool, pattern: bool) -> Option<bool> {
        if !matches!(self.peek().kind, TokenKind::Question) {
            return Some(false);
        }
        let question = self.advance();
        if rest || pattern {
            let (message, help) = if rest {
                (
                    ts::rest_parameter_optional(),
                    "remove the `?`: a rest parameter that gets no argument is an empty array",
                )
            } else {
                (
                    ts::binding_pattern_parameter_optional(),
                    "remove the `?` and give the parameter a default value: `{ name }: T = value`",
                )
            };
            self.error_at_with_help(question.span, message, vec![help.to_string()]);
            return None;
        }
        Some(true)
    }

    /// The `= value` after a parameter, if any. An optional parameter's default is
    /// reported but still parsed, so the rest of the list is checked too.
    fn parse_parameter_default(&mut self, rest: bool, optional: bool) -> Option<Option<ExprId>> {
        if !matches!(self.peek().kind, TokenKind::Equals) {
            return Some(None);
        }
        if rest {
            self.error_rest_parameter_default();
            return None;
        }
        if optional {
            self.error_at_peek_with_help(
                ts::parameter_question_mark_and_initializer(),
                vec!["drop the `?`: a parameter with a default is already optional".to_string()],
            );
        }
        self.advance();
        Some(Some(self.parse_expression()?))
    }

    /// Rest's default is the empty array, so an explicit one is rejected.
    fn error_rest_parameter_default(&mut self) {
        self.error_at_peek_with_help(
            ts::rest_parameter_initializer(),
            vec!["omit the `= …`; an unspecified rest defaults to `[]`".to_string()],
        );
    }

    /// A caller cannot skip an optional argument and still pass a later one, so a
    /// required parameter after an optional one is reported. Only the first is, and
    /// parsing continues.
    fn check_parameter_order<'p>(&mut self, params: impl IntoIterator<Item = ParamOrder<'p>>) {
        let mut follows_optional = false;
        for param in params {
            if param.optional {
                follows_optional = true;
                continue;
            }
            if !follows_optional || !param.required {
                continue;
            }
            let label = match param.name {
                Some(name) => format!("parameter `{name}`"),
                None => "destructured parameter".to_string(),
            };
            self.error_at_with_help(
                param.span,
                ts::required_parameter_after_optional(),
                vec![format!(
                    "the {label} is required: make it optional too (`x?: T`), give it a \
                     default (`x: T = …`), or move it before the optional parameters"
                )],
            );
            return;
        }
    }

    /// Drop a `;` that ASI inserted directly before `next`, where the grammar requires
    /// `next` and so no statement can have ended. ASI is a token-stream pre-pass with no
    /// parser feedback, so it cannot see that a `}` ends a `do` body rather than a
    /// statement, or that the `{` after a signature's return annotation opens its body.
    fn eat_asi_semicolon_before(&mut self, next: TokenKind) {
        if matches!(self.peek().kind, TokenKind::Semicolon) && self.peek_at(1).kind == next {
            self.advance();
        }
    }

    fn parse_block(&mut self) -> Option<StmtId> {
        self.eat_asi_semicolon_before(TokenKind::LeftBrace);
        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec!["the body goes in braces: `{ … }`".to_string()],
            );
            return None;
        }
        let open = self.advance();
        self.block_depth += 1;

        let mut stmts = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RightBrace | TokenKind::Eof) {
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            let pos_before = self.pos;
            if let Some(id) = self.parse_statement() {
                stmts.push(id);
                stmts.extend(self.take_trailing_declarators());
            } else {
                self.recover();
                if self.pos == pos_before && !self.is_at_eof() {
                    self.advance();
                }
            }
        }

        self.block_depth -= 1;
        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec!["a block ends with `}`: close each `{` that is open".to_string()],
            );
            return None;
        }
        let close = self.advance();

        let span = self.span(open.span.start, close.span.end);
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(stmts),
                span,
            }),
            &mut self.fatal,
        )
    }

    // Control-flow bodies accept either a braced block or a single statement;
    // `if (c) return x;` is identical to `if (c) { return x; }` under our type
    // system (forgiveness principle). Downstream passes assume a `Block`, so a
    // braceless statement is wrapped in one.
    fn parse_control_body(&mut self) -> Option<StmtId> {
        if matches!(self.peek().kind, TokenKind::LeftBrace) {
            return self.parse_block();
        }
        // A binding here would go out of scope as soon as it was made. TypeScript
        // or JavaScript rejects each of these, so it is reported and then parsed
        // as usual. Only a declaration is reported: a `let` followed by
        // anything else already fails to parse.
        let keyword = match self.peek().kind {
            TokenKind::Let => Some("let"),
            TokenKind::Const => Some("const"),
            TokenKind::Function => Some("function"),
            // A nested `class` is reported wherever it is: see `parse_class_decl`.
            TokenKind::Interface => Some("interface"),
            TokenKind::Enum => Some("enum"),
            _ if self.peek_identifier_text_is("type") => Some("type"),
            _ => None,
        };
        // After `let`/`const`, a bracket or brace starts a destructuring
        // pattern; after `type`, which is also an ordinary identifier, it is an
        // index or nothing a declaration can be.
        let declares = match self.peek_at(1).kind {
            TokenKind::Identifier => true,
            TokenKind::LeftBracket | TokenKind::LeftBrace => !matches!(keyword, Some("type")),
            _ => false,
        };
        if let Some(keyword) = keyword
            && declares
        {
            // tsc accepts a function or an enum here, so that error is ours.
            let message = match keyword {
                "function" => Some("a"),
                "enum" => Some("an"),
                _ => None,
            }
            .map_or_else(
                || ts::declaration_outside_block(keyword),
                |article| {
                    format!(
                        "{article} `{keyword}` declaration can't be the body of a statement \
                         without braces"
                    )
                },
            );
            self.error_at_peek_with_help(
                message,
                vec![format!("wrap it in braces: `{{ {keyword} … }}`")],
            );
        }
        self.block_depth += 1;
        let stmt = self.parse_statement();
        self.block_depth -= 1;
        let stmt = stmt?;
        let mut stmts = vec![stmt];
        stmts.extend(self.take_trailing_declarators());
        let first = parse_arena_result(self.ast.try_stmt(stmt), &mut self.fatal)?.span;
        let last_id = stmts.last().copied().unwrap_or(stmt);
        let last = parse_arena_result(self.ast.try_stmt(last_id), &mut self.fatal)?.span;
        let span = self.span(first.start, last.end);
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(stmts),
                span,
            }),
            &mut self.fatal,
        )
    }

    /// A loop body may also be a lone `;`: `while (advance());` does all its work in
    /// the header. Branches do not accept it; see `parse_branch_body`.
    fn parse_loop_body(&mut self) -> Option<StmtId> {
        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            return self.parse_control_body();
        }
        self.empty_body_at_semicolon()
    }

    /// An `if` or `else` body. Unlike a loop, a branch cannot be a lone `;`: `if (c);`
    /// silently detaches the block meant to follow it. The `;` is reported, then
    /// consumed as an empty body so an `else` after it doesn't cascade into a second error.
    fn parse_branch_body(&mut self, keyword: &str) -> Option<StmtId> {
        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            return self.parse_control_body();
        }
        self.error_at_peek_with_help(
            if keyword == "if" {
                ts::empty_if_body()
            } else {
                format!("`{keyword}` has an empty body")
            },
            vec![format!(
                "remove the `;` after `{keyword}`: it is the whole body"
            )],
        );
        self.empty_body_at_semicolon()
    }

    /// Consumes a lone `;` as an empty block spanning it.
    fn empty_body_at_semicolon(&mut self) -> Option<StmtId> {
        let semi = self.advance();
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(vec![]),
                span: semi.span,
            }),
            &mut self.fatal,
        )
    }

    fn parse_if(&mut self) -> Option<StmtId> {
        self.with_recursion_limit(Self::parse_if_inner)
    }

    fn parse_if_inner(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        let condition = self.parse_paren_condition()?;
        let then_block = self.parse_branch_body("if")?;

        let else_block = if matches!(self.peek().kind, TokenKind::Else) {
            self.advance();
            if matches!(self.peek().kind, TokenKind::If) {
                Some(self.parse_if()?)
            } else {
                Some(self.parse_branch_body("else")?)
            }
        } else {
            None
        };

        let end = match else_block {
            Some(id) => {
                parse_arena_result(self.ast.try_stmt(id), &mut self.fatal)?
                    .span
                    .end
            }
            None => {
                parse_arena_result(self.ast.try_stmt(then_block), &mut self.fatal)?
                    .span
                    .end
            }
        };

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::If {
                    condition,
                    then_block,
                    else_block,
                },
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_while(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        let condition = self.parse_paren_condition()?;
        let body = self.parse_loop_body()?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::While { condition, body },
                span: self.span(kw.span.start, body_end),
            }),
            &mut self.fatal,
        )
    }

    // Disambiguates C-style for, for-in and for-of via non-consuming lookahead.
    fn parse_for(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        // `for await (…)`: there are no promises to wait for, so name the
        // rewrite and read the loop as a plain `for`.
        if self.peek_identifier_text_is("await")
            && matches!(self.peek_at(1).kind, TokenKind::LeftParen)
        {
            let tok = self.advance();
            self.error_at_with_help(
                tok.span,
                "`for await` is not supported",
                vec![
                    "calls return their values directly: remove `await` and write \
                     `for (const e of …)`"
                        .to_string(),
                ],
            );
        }
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a `for` loop is written `for (let i = 0; i < n; i++) { … }`".to_string()],
            );
            return None;
        }
        self.advance();

        if let Some(in_at) = self.scan_for_in_head() {
            return self.parse_for_in_tail(kw, in_at);
        }
        if self.scan_for_of_shape() {
            self.parse_for_of_tail(kw)
        } else {
            self.parse_c_for_tail(kw)
        }
    }

    /// The `in` token after a name or pattern, optionally preceded by `let` or
    /// `const`. Recognize patterns too so their rejection names the loop syntax.
    fn scan_for_in_head(&self) -> Option<usize> {
        let binding_at = self.pos
            + usize::from(matches!(
                self.peek().kind,
                TokenKind::Let | TokenKind::Const
            ));
        let in_at = match self.tokens.get(binding_at)?.kind {
            TokenKind::Identifier => binding_at + 1,
            TokenKind::LeftBracket => self.scan_past_balanced(
                binding_at,
                |k| matches!(k, TokenKind::LeftBracket),
                |k| matches!(k, TokenKind::RightBracket),
            )?,
            TokenKind::LeftBrace => self.scan_past_balanced(
                binding_at,
                |k| matches!(k, TokenKind::LeftBrace),
                |k| matches!(k, TokenKind::RightBrace),
            )?,
            _ => return None,
        };
        matches!(self.tokens.get(in_at)?.kind, TokenKind::In).then_some(in_at)
    }

    /// `for (k in obj)` iterates the keys of `obj` that `Object.keys` lists, and
    /// none when `obj` is nullish. It becomes a `for-of` over those keys, with
    /// `obj` held first so it runs once. A loop variable declared outside the
    /// loop receives each key from a fresh binding the loop declares.
    fn parse_for_in_tail(&mut self, kw: Token, in_at: usize) -> Option<StmtId> {
        let binding_kind = match self.peek().kind {
            TokenKind::Let => Some(crate::BindingKind::Let),
            TokenKind::Const => Some(crate::BindingKind::Const),
            _ => None,
        };
        if binding_kind.is_some() {
            self.advance();
        }
        let name = if matches!(
            self.peek().kind,
            TokenKind::LeftBracket | TokenKind::LeftBrace
        ) {
            self.error_at_peek_with_help(
                ts::for_in_destructuring(),
                vec![
                    "use `for (const k in obj)` and read each value with `obj[k]`".to_string(),
                    "or use `for (const [k, v] of Object.entries(obj))` for key-value pairs"
                        .to_string(),
                ],
            );
            self.pos = in_at;
            None
        } else {
            let name_tok = self.advance();
            Some(self.ident_from_token(&name_tok))
        };
        self.advance();

        let object = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["a `for…in` loop is written `for (const key in object) { … }`".to_string()],
            );
            return None;
        }
        self.advance();
        let body = self.parse_loop_body()?;
        let body_span = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?.span;
        let loop_span = self.span(kw.span.start, body_span.end);

        let Some(name) = name else {
            // The diagnostic prevents compilation. Consume the whole invalid loop
            // so recovery preserves sibling heads and enclosing braces, but do not
            // infer its body without the rejected bindings. Keep the original body
            // block in the arena so its destructuring declarations are lowered.
            return parse_arena_result(
                self.ast.try_push_stmt(Stmt {
                    kind: StmtKind::Block(Vec::new()),
                    span: loop_span,
                }),
                &mut self.fatal,
            );
        };

        let held = self.hold_for_in_object(object)?;
        let keys = self.for_in_keys(&held)?;
        let (binding_kind, binding, body) = if let Some(kind) = binding_kind {
            (kind, name, body)
        } else {
            let (key, body) = self.copy_key_to_outer(name, body, body_span)?;
            (crate::BindingKind::Const, key, body)
        };
        let for_of = parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::ForOf {
                    binding_kind,
                    name: binding,
                    ty: None,
                    iter: keys,
                    body,
                },
                span: loop_span,
            }),
            &mut self.fatal,
        )?;
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(vec![held.statement, for_of]),
                span: loop_span,
            }),
            &mut self.fatal,
        )
    }

    /// For `for (k in obj)` with `k` declared outside the loop: the loop binds a
    /// fresh key, and its body starts by copying that key into `k`. Nested
    /// loops share the key's name: each copies before its body runs.
    fn copy_key_to_outer(
        &mut self,
        outer: Ident,
        body: StmtId,
        body_span: Span,
    ) -> Option<(Ident, StmtId)> {
        let span = outer.span;
        let key = Ident {
            name: FOR_IN_KEY.to_string(),
            span,
        };
        let key_expr = self.synthetic_expr(span, ExprKind::Identifier(key.clone()))?;
        let copy = parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Assign {
                    target: outer,
                    value: key_expr,
                },
                span,
            }),
            &mut self.fatal,
        )?;
        let body = parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(vec![copy, body]),
                span: body_span,
            }),
            &mut self.fatal,
        )?;
        Some((key, body))
    }

    /// `let #for_in_object = object;`, so the guard and `Object.keys` read one
    /// evaluation. It is a `let`, never reassigned: a `const` alias of a
    /// type-parameter value breaks the guard's narrowing (SUB-2171). `#` cannot
    /// start a source identifier.
    fn hold_for_in_object(&mut self, object: ExprId) -> Option<HeldForInObject> {
        let span = parse_arena_result(self.ast.try_expr(object), &mut self.fatal)?.span;
        let name = Ident {
            name: FOR_IN_OBJECT.to_string(),
            span,
        };
        let statement = parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Let {
                    name: name.clone(),
                    ty: None,
                    value: object,
                    doc: None,
                },
                span,
            }),
            &mut self.fatal,
        )?;
        Some(HeldForInObject { name, statement })
    }

    /// `held === undefined || held === null ? [] : Object.keys(held)`, which
    /// puts `held`'s span on every synthesized node so a diagnostic about it
    /// points at the `for…in` object.
    fn for_in_keys(&mut self, held: &HeldForInObject) -> Option<ExprId> {
        let span = held.name.span;
        let undefined = self.synthetic_expr(
            span,
            ExprKind::Identifier(Ident {
                name: "undefined".to_string(),
                span,
            }),
        )?;
        self.ast.synthetic_undefined.insert(undefined);
        let null = self.synthetic_expr(span, ExprKind::Null)?;
        let is_undefined = self.held_equals(held, undefined)?;
        let is_null = self.held_equals(held, null)?;
        let cond = self.synthetic_expr(
            span,
            ExprKind::Binary {
                op: BinOp::Or,
                lhs: is_undefined,
                rhs: is_null,
            },
        )?;
        let none = self.synthetic_expr(span, ExprKind::ArrayLiteral { elements: vec![] })?;
        let namespace = self.synthetic_expr(
            span,
            ExprKind::Identifier(Ident {
                name: "Object".to_string(),
                span,
            }),
        )?;
        let callee = self.synthetic_expr(
            span,
            ExprKind::FieldAccess {
                receiver: namespace,
                name: Ident {
                    name: "keys".to_string(),
                    span,
                },
            },
        )?;
        let argument = self.synthetic_expr(span, ExprKind::Identifier(held.name.clone()))?;
        let keys = self.synthetic_expr(
            span,
            ExprKind::Call {
                callee,
                type_args: None,
                args: vec![argument],
            },
        )?;
        self.synthetic_expr(
            span,
            ExprKind::Ternary {
                cond,
                then_: none,
                else_: keys,
            },
        )
    }

    fn held_equals(&mut self, held: &HeldForInObject, other: ExprId) -> Option<ExprId> {
        let object =
            self.synthetic_expr(held.name.span, ExprKind::Identifier(held.name.clone()))?;
        self.synthetic_expr(
            held.name.span,
            ExprKind::Binary {
                op: BinOp::Eq,
                lhs: object,
                rhs: other,
            },
        )
    }

    fn synthetic_expr(&mut self, span: Span, kind: ExprKind) -> Option<ExprId> {
        parse_arena_result(self.ast.try_push_expr(Expr { kind, span }), &mut self.fatal)
    }

    // Counts bracket/angle depth to skip past optional type annotations.
    fn scan_for_of_shape(&self) -> bool {
        if !matches!(self.peek().kind, TokenKind::Let | TokenKind::Const) {
            return false;
        }
        // Object patterns are tentatively accepted here; `parse_for_of_tail` rejects them.
        let (start, mut depth) = match self.peek_at(1).kind {
            TokenKind::Identifier => match self.peek_at(2).kind {
                TokenKind::Identifier if self.peek_at_is_word(2, "of") => return true,
                TokenKind::Colon => (3, 0usize),
                _ => return false,
            },
            TokenKind::LeftBracket | TokenKind::LeftBrace => (2, 1usize),
            _ => return false,
        };
        let mut i = start;
        loop {
            match self.peek_at(i).kind {
                TokenKind::Eof => return false,
                TokenKind::LessThan
                | TokenKind::LeftParen
                | TokenKind::LeftBracket
                | TokenKind::LeftBrace => {
                    depth += 1;
                }
                TokenKind::GreaterThan
                | TokenKind::RightParen
                | TokenKind::RightBracket
                | TokenKind::RightBrace => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                // A user type literally named `of` in the annotation would
                // misclassify here and error loudly downstream — acceptable.
                TokenKind::Identifier if depth == 0 && self.peek_at_is_word(i, "of") => {
                    return true;
                }
                TokenKind::Equals | TokenKind::Semicolon if depth == 0 => return false,
                _ => {}
            }
            i += 1;
        }
    }

    // The trailing `;` of init-statement parsers doubles as the first `;` of the for header.
    fn parse_c_for_tail(&mut self, kw: Token) -> Option<StmtId> {
        let init = match self.peek().kind {
            TokenKind::Semicolon => {
                self.advance();
                Vec::new()
            }
            TokenKind::Let | TokenKind::Const => {
                self.trailing_declarators.clear();
                let is_const = matches!(self.peek().kind, TokenKind::Const);
                let mut init = vec![self.parse_let_or_const(is_const)?];
                init.extend(self.take_trailing_declarators());
                init
            }
            _ => self.parse_for_init_expressions()?,
        };
        let for_stmt = self.finish_c_for(kw, init.clone());
        if for_stmt.is_none() {
            self.discard_detached_patterns(&init);
        }
        for_stmt
    }

    fn finish_c_for(&mut self, kw: Token, init: Vec<StmtId>) -> Option<StmtId> {
        let condition = if matches!(self.peek().kind, TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec![
                    "a second `;` follows the condition of a `for`: `for (let i = 0; i < n; \
                     i++) { … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let update = if matches!(self.peek().kind, TokenKind::RightParen) {
            None
        } else {
            Some(self.parse_for_update_stmt()?)
        };
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec![
                    "`)` follows the update of a `for`: `for (let i = 0; i < n; i++) { … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let body = self.parse_loop_body()?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::For {
                    init,
                    condition,
                    update,
                    body,
                },
                span: self.span(kw.span.start, body_end),
            }),
            &mut self.fatal,
        )
    }

    /// Pattern lowering expands a destructuring declaration only where a block, the
    /// program or a `for` head holds it, so one parsed into the arena whose
    /// statement then failed (a `for` loop, a later declarator, a nested `export`)
    /// would otherwise reach inference unlowered.
    fn discard_detached_patterns(&mut self, stmts: &[StmtId]) {
        for &id in stmts {
            let Some(stmt) = parse_arena_result(self.ast.try_stmt_mut(id), &mut self.fatal) else {
                return;
            };
            if matches!(
                stmt.kind,
                StmtKind::LetPattern { .. } | StmtKind::ConstPattern { .. }
            ) {
                stmt.kind = StmtKind::Block(Vec::new());
            }
        }
    }

    /// `i = 0, j = n` in a `for` initializer runs each expression in turn, so each
    /// becomes its own statement, as each declarator of a `let` head does.
    fn parse_for_init_expressions(&mut self) -> Option<Vec<StmtId>> {
        let mut init = vec![self.parse_for_clause_expr()?];
        while matches!(self.peek().kind, TokenKind::Comma) {
            self.advance();
            init.push(self.parse_for_clause_expr()?);
        }
        if !self.at_statement_end() {
            let last = parse_arena_result(self.ast.try_stmt(*init.last()?), &mut self.fatal)?;
            let what = if matches!(last.kind, StmtKind::Expr(_)) {
                "expression"
            } else {
                "assignment"
            };
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec![format!(
                    "write `;` after {what}: `for (let i = 0; i < n; i++) {{ … }}`"
                )],
            );
            return None;
        }
        self.finish_statement();
        Some(init)
    }

    /// `i++, j--` in a `for` update runs each expression in turn, so it becomes a
    /// block of their statements; it declares nothing, so the block scopes nothing.
    fn parse_for_update_stmt(&mut self) -> Option<StmtId> {
        let first = self.parse_for_clause_expr()?;
        if !matches!(self.peek().kind, TokenKind::Comma) {
            return Some(first);
        }
        let mut stmts = vec![first];
        while matches!(self.peek().kind, TokenKind::Comma) {
            self.advance();
            stmts.push(self.parse_for_clause_expr()?);
        }
        let start = parse_arena_result(self.ast.try_stmt(first), &mut self.fatal)?
            .span
            .start;
        let span = self.span(start, self.prev_token_end());
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(stmts),
                span,
            }),
            &mut self.fatal,
        )
    }

    fn parse_for_clause_expr(&mut self) -> Option<StmtId> {
        let expr_id = self.parse_expression()?;
        let span = parse_arena_result(self.ast.try_expr(expr_id), &mut self.fatal)?.span;
        let kind = self.statement_kind_for(expr_id)?;
        parse_arena_result(self.ast.try_push_stmt(Stmt { kind, span }), &mut self.fatal)
    }

    fn parse_for_of_tail(&mut self, kw: Token) -> Option<StmtId> {
        let binding_tok = self.advance();
        let binding_kind = match binding_tok.kind {
            TokenKind::Let => crate::BindingKind::Let,
            TokenKind::Const => crate::BindingKind::Const,
            _ => return self.invariant_failure("scan_for_of_shape gated this"),
        };
        let (name, binding) = match self.peek().kind {
            TokenKind::LeftBracket => {
                let b = self.parse_binding()?;
                (None, Some(b))
            }
            TokenKind::LeftBrace => {
                let b = self.parse_binding()?;
                self.error_at(
                    b.span(),
                    "object destructuring is not supported in `for-of`; use array destructuring or unpack inside the loop body",
                );
                return None;
            }
            _ => {
                let name_tok = self.expect_binding_identifier(
                    ts::variable_declaration_expected,
                    "a `for…of` loop is written `for (const item of items) { … }`",
                )?;
                (Some(self.ident_from_token(&name_tok)), None)
            }
        };
        let ty = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            Some(self.parse_type_annotation()?)
        } else {
            None
        };
        if !self.peek_identifier_text_is("of") {
            self.error_at_peek_with_help(
                ts::token_expected("of"),
                vec!["a `for…of` loop is written `for (const item of items) { … }`".to_string()],
            );
            return None;
        }
        self.advance();

        let iter = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["a `for…of` loop is written `for (const item of items) { … }`".to_string()],
            );
            return None;
        }
        self.advance();

        let body = self.parse_loop_body()?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;
        let kind = match (binding, name) {
            (Some(binding), _) => StmtKind::ForOfPattern {
                binding_kind,
                binding,
                ty,
                iter,
                body,
            },
            (None, Some(name)) => StmtKind::ForOf {
                binding_kind,
                name,
                ty,
                iter,
                body,
            },
            (None, None) => return self.invariant_failure("either binding or name must be Some"),
        };
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind,
                span: self.span(kw.span.start, body_end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_do_while(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        let body = self.parse_loop_body()?;
        self.eat_asi_semicolon_before(TokenKind::While);
        if !matches!(self.peek().kind, TokenKind::While) {
            self.error_at_peek_with_help(
                ts::token_expected("while"),
                vec!["a `do` loop is written `do { … } while (test);`".to_string()],
            );
            return None;
        }
        self.advance();
        let condition = self.parse_paren_condition()?;
        // ECMAScript inserts the terminator after a do-while's `)` unconditionally, so the
        // `;` is optional here — ASI can't supply it, since that `)` closes a `while`
        // header everywhere else.
        let end = if matches!(self.peek().kind, TokenKind::Semicolon) {
            self.advance().span.end
        } else {
            parse_arena_result(self.ast.try_expr(condition), &mut self.fatal)?
                .span
                .end
        };
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::DoWhile { body, condition },
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    // Multiple consecutive `case`/`default` labels share the next body.
    fn parse_switch(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec![
                    "a `switch` is written `switch (value) { case 1: …; break; default: … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();
        let discriminant = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec![
                    "a `switch` is written `switch (value) { case 1: …; break; default: … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec![
                    "a `switch` is written `switch (value) { case 1: …; break; default: … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();
        self.block_depth += 1;
        let arms = self.parse_switch_arms();
        self.block_depth -= 1;
        let (cases, default) = arms?;

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec![
                    "a `switch` is written `switch (value) { case 1: …; break; default: … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        let close = self.advance();

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Switch {
                    discriminant,
                    cases,
                    default,
                },
                span: self.span(kw.span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    // Reads the arms up to the closing `}`, which is left for the caller.
    fn parse_switch_arms(&mut self) -> Option<(Vec<SwitchCase>, Option<SwitchDefault>)> {
        let mut cases: Vec<SwitchCase> = Vec::new();
        let mut default: Option<SwitchDefault> = None;
        let mut pending_values: Vec<ExprId> = Vec::new();
        let mut pending_label_start: Option<u32> = None;
        let mut pending_default: Option<Span> = None;

        loop {
            match self.peek().kind {
                TokenKind::Eof => break,
                // ASI inserts `;` after `:` on a newline — treat it as a no-op here.
                TokenKind::Semicolon => {
                    self.advance();
                }
                TokenKind::RightBrace => {
                    // Case bodies are required (typechecker enforces break/return termination).
                    if pending_label_start.is_some() {
                        self.error_at_peek(
                            "expected case body before `}` — case labels must be followed by statements",
                        );
                        return None;
                    }
                    break;
                }
                TokenKind::Case => {
                    let case_kw = self.advance();
                    if pending_label_start.is_none() {
                        pending_label_start = Some(case_kw.span.start);
                    }
                    let value = self.parse_expression()?;
                    if !matches!(self.peek().kind, TokenKind::Colon) {
                        self.error_at_peek_with_help(
                            ts::token_expected(":"),
                            vec![
                                "a clause of a `switch` is written `case value: …; break;`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    self.advance();
                    pending_values.push(value);
                }
                TokenKind::Default => {
                    let kw_tok = self.advance();
                    if default.is_some() {
                        self.error_at_with_help(
                            kw_tok.span,
                            ts::duplicate_default_clause(),
                            vec![
                                "keep one `default` clause: move the other's statements into \
                                 it, or into a `case`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    if !matches!(self.peek().kind, TokenKind::Colon) {
                        self.error_at_peek_with_help(
                            ts::token_expected(":"),
                            vec![
                                "the default clause of a `switch` is written `default: …`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    self.advance();
                    if pending_label_start.is_none() {
                        pending_label_start = Some(kw_tok.span.start);
                    }
                    pending_default = Some(kw_tok.span);
                }
                _ => {
                    if pending_label_start.is_none() {
                        self.error_at_peek_with_help(
                            ts::case_or_default_expected(),
                            vec![
                                "start each clause of the `switch` with `case value:` or \
                                 `default:`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    let Some(label_start) = pending_label_start else {
                        return self.invariant_failure("switch arm has no label");
                    };
                    let body = self.parse_switch_arm_body(label_start)?;
                    let arm_span =
                        parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?.span;
                    if !pending_values.is_empty() {
                        let first = parse_arena_result(
                            self.ast.try_expr(pending_values[0]),
                            &mut self.fatal,
                        )?
                        .span
                        .start;
                        let case_span = self.span(first, arm_span.end);
                        cases.push(SwitchCase {
                            values: std::mem::take(&mut pending_values),
                            body,
                            span: case_span,
                        });
                    }
                    if let Some(def_kw_span) = pending_default.take() {
                        default = Some(SwitchDefault {
                            body,
                            span: self.span(def_kw_span.start, arm_span.end),
                        });
                    }
                    pending_label_start = None;
                }
            }
        }
        Some((cases, default))
    }

    // `body_start` is the label keyword's offset so diagnostics point at the label.
    fn parse_switch_arm_body(&mut self, body_start: u32) -> Option<StmtId> {
        let mut stmts: Vec<StmtId> = Vec::new();
        let mut end_offset = body_start;
        loop {
            if matches!(
                self.peek().kind,
                TokenKind::Case | TokenKind::Default | TokenKind::RightBrace | TokenKind::Eof
            ) {
                break;
            }
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                end_offset = self.peek().span.end;
                self.advance();
                continue;
            }
            let pos_before = self.pos;
            if let Some(id) = self.parse_statement() {
                stmts.push(id);
                stmts.extend(self.take_trailing_declarators());
                let last = stmts.last().copied().unwrap_or(id);
                end_offset = parse_arena_result(self.ast.try_stmt(last), &mut self.fatal)?
                    .span
                    .end;
            } else {
                self.recover();
                if self.pos == pos_before && !self.is_at_eof() {
                    self.advance();
                }
                // Recovery consumed tokens but produced no statement; advance the body
                // end past them so the arm span can't end before its own case value.
                end_offset = end_offset.max(self.prev_token_end());
            }
        }
        let span = self.span(body_start, end_offset);
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Block(stmts),
                span,
            }),
            &mut self.fatal,
        )
    }

    fn parse_break(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["a `break` ends with `;`: `break;`, or `break label;`".to_string()],
            );
            return None;
        }
        let semi = self.advance();
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Break,
                span: self.span(kw.span.start, semi.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_continue(&mut self) -> Option<StmtId> {
        let kw = self.advance();
        if !matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["a `continue` ends with `;`: `continue;`, or `continue label;`".to_string()],
            );
            return None;
        }
        let semi = self.advance();
        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Continue,
                span: self.span(kw.span.start, semi.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_return(&mut self) -> Option<StmtId> {
        let kw = self.advance();

        let value = if matches!(self.peek().kind, TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };

        if !self.at_statement_end() {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["a `return` ends with `;`: `return value;`".to_string()],
            );
            return None;
        }
        let end = self.finish_statement();

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Return(value),
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_throw(&mut self) -> Option<StmtId> {
        let kw = self.advance();

        if matches!(self.peek().kind, TokenKind::Semicolon) {
            self.error_at_peek_with_help(
                ts::expression_expected(),
                vec!["throw new Error(\"message\");".to_string()],
            );
            return None;
        }

        let value = self.parse_expression()?;

        if !self.at_statement_end() {
            self.error_at_peek_with_help(
                ts::token_expected(";"),
                vec!["a `throw` ends with `;`: `throw new Error(\"message\");`".to_string()],
            );
            return None;
        }
        let end = self.finish_statement();

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Throw { value },
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_try(&mut self) -> Option<StmtId> {
        let kw = self.advance();

        let body = self.parse_block()?;

        let mut catches: Vec<CatchClause> = Vec::new();
        let mut finally: Option<StmtId> = None;
        let mut tail_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;

        loop {
            match self.peek().kind {
                TokenKind::Catch => {
                    if finally.is_some() {
                        self.error_at_peek_with_help(
                            ts::token_expected("try"),
                            vec![
                                "the `catch` clause comes before `finally`: `try { … } catch \
                                 (error) { … } finally { … }`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    let clause = self.parse_catch_clause()?;
                    tail_end = clause.span.end;
                    catches.push(clause);
                }
                TokenKind::Finally => {
                    if finally.is_some() {
                        self.error_at_peek_with_help(
                            ts::token_expected("try"),
                            vec![
                                "a `try` has one `finally` clause at most: `try { … } catch \
                                 (error) { … } finally { … }`"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    self.advance();
                    let block = self.parse_block()?;
                    tail_end = parse_arena_result(self.ast.try_stmt(block), &mut self.fatal)?
                        .span
                        .end;
                    finally = Some(block);
                }
                _ => break,
            }
        }

        if catches.is_empty() && finally.is_none() {
            self.error_at_with_help(
                self.span(kw.span.start, tail_end),
                ts::catch_or_finally_expected(),
                vec![
                    "add a `catch (error) { … }` or a `finally { … }` after the `try` block"
                        .to_string(),
                ],
            );
            return None;
        }

        parse_arena_result(
            self.ast.try_push_stmt(Stmt {
                kind: StmtKind::Try {
                    body,
                    catches,
                    finally,
                },
                span: self.span(kw.span.start, tail_end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_catch_clause(&mut self) -> Option<CatchClause> {
        let kw = self.advance();

        let (binding, ty) = if matches!(self.peek().kind, TokenKind::LeftBrace) {
            // This binding is inaccessible to source code, including nested catches.
            (
                Ident {
                    name: "#catch".into(),
                    span: kw.span,
                },
                None,
            )
        } else {
            self.parse_catch_binding()?
        };

        let body = self.parse_block()?;
        let body_end = parse_arena_result(self.ast.try_stmt(body), &mut self.fatal)?
            .span
            .end;

        Some(CatchClause {
            binding,
            ty,
            body,
            span: self.span(kw.span.start, body_end),
        })
    }

    fn parse_catch_binding(&mut self) -> Option<(Ident, Option<TypeAnnotation>)> {
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a `catch` clause is written `catch (error) { … }`".to_string()],
            );
            return None;
        }
        self.advance();
        let name_tok = self.expect_binding_identifier(
            ts::identifier_expected,
            "name the caught error: `catch (error) { … }`",
        )?;
        let binding = self.ident_from_token(&name_tok);
        let ty = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            if self.reject_any_catch_annotation() {
                // The error is reported; parsing continues as an unannotated catch.
                None
            } else {
                Some(self.parse_type_annotation()?)
            }
        } else {
            None
        };
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["a `catch` clause is written `catch (error) { … }`".to_string()],
            );
            return None;
        }
        self.advance();
        Some((binding, ty))
    }

    /// Reports `catch (e: any)` and consumes the `any`, returning whether it did.
    /// Only exactly `any)` is handled; compound types keep the general diagnostic.
    fn reject_any_catch_annotation(&mut self) -> bool {
        let is_bare_any = self.peek_identifier_text_is("any")
            && matches!(self.peek_at(1).kind, TokenKind::RightParen);
        if !is_bare_any {
            return false;
        }
        let any_tok = self.advance();
        // The general `any` help suggests `unknown`, which a catch binding refuses.
        self.error_at_with_help(
            any_tok.span,
            "`any` is not supported".to_string(),
            vec![
                "write `catch (e)` to catch every thrown error, or name an error class, \
                 as in `catch (e: RangeError)`, to catch only that type"
                    .to_string(),
            ],
        );
        true
    }

    fn parse_paren_condition(&mut self) -> Option<ExprId> {
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["the condition is written in parentheses: `(test)`".to_string()],
            );
            return None;
        }
        self.advance();
        let expr = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["the condition is written in parentheses: `(test)`".to_string()],
            );
            return None;
        }
        self.advance();
        Some(expr)
    }

    fn parse_predicate_or_return_type(
        &mut self,
        type_pos: TypePos,
    ) -> Option<(
        Option<TypeAnnotation>,
        Option<crate::TypePredicateAnnotation>,
    )> {
        if matches!(self.peek().kind, TokenKind::Identifier) && self.peek_at_is_word(1, "is") {
            let param_tok = self.advance();
            let param = self.ident_from_token(&param_tok);
            self.advance();
            let asserted = self.parse_type_annotation_in(type_pos)?;
            let span = self.span(param.span.start, asserted.span.end);
            return Some((
                None,
                Some(crate::TypePredicateAnnotation {
                    asserts: false,
                    param,
                    asserted: Some(asserted),
                    span,
                }),
            ));
        }
        if self.starts_assertion(self.peek(), self.peek_at(1)) {
            let start = self.advance().span.start;
            let param_tok = self.advance();
            let param = self.ident_from_token(&param_tok);
            let asserted = if self.peek_identifier_text_is("is") {
                self.advance();
                Some(self.parse_type_annotation_in(type_pos)?)
            } else {
                None
            };
            let end = asserted.as_ref().map_or(param.span.end, |a| a.span.end);
            let span = self.span(start, end);
            return Some((
                None,
                Some(crate::TypePredicateAnnotation {
                    asserts: true,
                    param,
                    asserted,
                    span,
                }),
            ));
        }
        Some((Some(self.parse_type_annotation_in(type_pos)?), None))
    }

    /// `asserts` followed by a parameter name on the same line, as in tsc. A
    /// type named `asserts` is still a type: `x: asserts` has no name after it.
    fn starts_assertion(&self, first: &Token, second: &Token) -> bool {
        self.token_is_word(first, "asserts")
            && matches!(second.kind, TokenKind::Identifier)
            && !self.source_has_line_break(first.span.end, second.span.start)
    }

    fn parse_type_annotation(&mut self) -> Option<TypeAnnotation> {
        self.parse_type_annotation_in(TypePos::Anywhere)
    }

    fn parse_type_annotation_in(&mut self, type_pos: TypePos) -> Option<TypeAnnotation> {
        // A leading `|` (prettier's multiline format) is accepted and discarded.
        let leading_pipe = matches!(self.peek().kind, TokenKind::Pipe);
        if leading_pipe {
            self.advance();
        }
        let first = self.parse_type_array(type_pos)?;
        if !matches!(self.peek().kind, TokenKind::Pipe) {
            return Some(first);
        }
        let start = first.span.start;
        let mut end = first.span.end;
        let mut members = vec![first];
        while matches!(self.peek().kind, TokenKind::Pipe) {
            self.advance();
            let member = self.parse_type_array(type_pos)?;
            end = member.span.end;
            members.push(member);
        }
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Union(members),
            span: self.span(start, end),
        })
    }

    fn parse_type_array(&mut self, type_pos: TypePos) -> Option<TypeAnnotation> {
        self.with_recursion_limit(|parser| parser.parse_type_array_inner(type_pos))
    }

    fn parse_type_array_inner(&mut self, type_pos: TypePos) -> Option<TypeAnnotation> {
        // `keyof` is contextual, not reserved: TypeScript allows it as an ordinary
        // identifier, and so does Submilli. It is an operator only when another type
        // follows it, which an identifier in type position never does.
        if self.is_contextual_type_operator(self.pos, "keyof") {
            let kw = self.advance();
            let operand = self.parse_type_array(type_pos)?;
            let span = self.span(kw.span.start, operand.span.end);
            return Some(TypeAnnotation {
                kind: TypeAnnotationKind::KeyOf(Box::new(operand)),
                span,
            });
        }
        if self.is_contextual_type_operator(self.pos, "readonly") {
            return self.parse_readonly_type(type_pos);
        }

        let mut ty = match self.peek().kind {
            TokenKind::TemplateHead(ref text) => self.parse_template_type(text.clone())?,
            TokenKind::TemplateNoSubstitution(ref text) => {
                let text = text.clone();
                let token = self.advance();
                TypeAnnotation {
                    kind: TypeAnnotationKind::StringLiteral(text),
                    span: token.span,
                }
            }

            // `typeof x` names the type of a *value*. Unlike `keyof` this is already a
            // reserved word (the `typeof x === "string"` guard uses it), so it needs no
            // contextual check — in type position it is only ever the operator. Built
            // here rather than returned early so the `[]` suffix loop below still runs,
            // making `typeof a[]` an array of it, as TypeScript parses it too.
            TokenKind::Typeof => {
                let kw = self.advance();
                let first = self.expect_identifier(
                    ts::identifier_expected,
                    "name a value after `typeof`: `typeof value` or `typeof value.field`",
                )?;
                let mut path = vec![self.type_name(first.span)?];
                let mut end = first.span.end;
                while matches!(self.peek().kind, TokenKind::Dot) {
                    self.advance();
                    let seg = self.expect_identifier_name(
                        ts::identifier_expected,
                        "write a property name after `.`: `typeof value.field`",
                    )?;
                    end = seg.span.end;
                    path.push(self.type_name(seg.span)?);
                }
                TypeAnnotation {
                    kind: TypeAnnotationKind::TypeOf { path },
                    span: self.span(kw.span.start, end),
                }
            }
            TokenKind::Identifier | TokenKind::Void => {
                // `void` never starts a qualified path.
                let leading_is_identifier = matches!(self.peek().kind, TokenKind::Identifier);
                let tok = self.advance();
                let first_span = tok.span;
                let mut path_end = first_span.end;
                let first_name = self.type_name(first_span)?;
                let mut path = vec![first_name.clone()];
                if leading_is_identifier {
                    while matches!(self.peek().kind, TokenKind::Dot) {
                        self.advance();
                        if !matches!(self.peek().kind, TokenKind::Identifier) {
                            self.error_at_peek_with_help(
                                ts::identifier_expected(),
                                vec!["a type of a namespace is written `ns.Name`".to_string()],
                            );
                            return None;
                        }
                        let seg = self.advance();
                        path_end = seg.span.end;
                        path.push(self.type_name(seg.span)?);
                    }
                }
                // Type arguments, like the `[]` suffix, must start on the type's line.
                let (args, end) = if matches!(self.peek().kind, TokenKind::LessThan)
                    && !self.line_break_before_peek()
                {
                    self.parse_type_argument_list()?
                } else {
                    (Vec::new(), path_end)
                };
                let outer_span = self.span(first_span.start, end);
                let kind = if path.len() == 1 {
                    if first_name.name == "any" {
                        self.error_at_with_help(
                            first_span,
                            "`any` is not supported",
                            vec![
                                "annotate a concrete type instead — an object shape \
                                 like `{ id: string }`, a named `interface`, or \
                                 `unknown` (a safe dynamic type you narrow before use)"
                                    .to_string(),
                            ],
                        );
                    }
                    TypeAnnotationKind::Name {
                        name: first_name,
                        args,
                    }
                } else {
                    TypeAnnotationKind::Qualified { path, args }
                };
                TypeAnnotation {
                    kind,
                    span: outer_span,
                }
            }
            // `null<T>` is meaningless — no type args after `null`.
            TokenKind::NullLiteral => {
                let tok = self.advance();
                TypeAnnotation {
                    kind: TypeAnnotationKind::Name {
                        name: self.type_name(tok.span)?,
                        args: Vec::new(),
                    },
                    span: tok.span,
                }
            }
            TokenKind::StringLiteral(_) => {
                let tok = self.advance();
                let span = tok.span;
                let TokenKind::StringLiteral(s) = tok.kind else {
                    // advance returns the token just matched, before moving the cursor.
                    unreachable!("advance preserves the matched StringLiteral variant");
                };
                TypeAnnotation {
                    kind: TypeAnnotationKind::StringLiteral(s),
                    span,
                }
            }
            TokenKind::NumberLiteral(_) => {
                let tok = self.advance();
                let span = tok.span;
                let TokenKind::NumberLiteral(v) = tok.kind else {
                    // advance returns the token just matched, before moving the cursor.
                    unreachable!("advance preserves the matched NumberLiteral variant");
                };
                // Canonicalize `-0.0` → `0.0` so literal type `0` matches both signs.
                let canonical = if v == 0.0 { 0.0 } else { v };
                TypeAnnotation {
                    kind: TypeAnnotationKind::NumberLiteral(crate::types::LiteralF64(canonical)),
                    span,
                }
            }
            TokenKind::BigIntLiteral(_) => {
                let tok = self.advance();
                let TokenKind::BigIntLiteral(digits) = tok.kind else {
                    // advance returns the token just matched, before moving the cursor.
                    unreachable!("advance preserves the matched BigIntLiteral variant");
                };
                TypeAnnotation {
                    kind: TypeAnnotationKind::BigIntLiteral(digits),
                    span: tok.span,
                }
            }
            TokenKind::Minus
                if matches!(
                    self.peek_at(1).kind,
                    TokenKind::NumberLiteral(_) | TokenKind::BigIntLiteral(_)
                ) =>
            {
                let minus = self.advance().span;
                let tok = self.advance();
                let span = self.span(minus.start, tok.span.end);
                let kind =
                    match tok.kind {
                        TokenKind::NumberLiteral(v) => TypeAnnotationKind::NumberLiteral(
                            crate::types::LiteralF64(if v == 0.0 { 0.0 } else { -v }),
                        ),
                        TokenKind::BigIntLiteral(digits) => TypeAnnotationKind::BigIntLiteral(
                            crate::types::negate_bigint_digits(&digits),
                        ),
                        // The guard admits only the two numeric literal tokens.
                        _ => unreachable!("guarded to a numeric literal after `-`"),
                    };
                TypeAnnotation { kind, span }
            }
            TokenKind::BooleanLiteral(value) => {
                let span = self.advance().span;
                TypeAnnotation {
                    kind: TypeAnnotationKind::BooleanLiteral(value),
                    span,
                }
            }
            TokenKind::LeftBrace => self.parse_object_type_annotation()?,
            TokenKind::LessThan => self.parse_generic_function_type_annotation()?,
            TokenKind::LeftParen if self.paren_at_opens_function_type(self.pos, type_pos) => {
                self.parse_function_type_annotation()?
            }
            TokenKind::LeftParen => self.parse_grouped_or_function_type()?,
            // Leading `[` is unambiguously a tuple (postfix `[]` can only follow a base type).
            TokenKind::LeftBracket => self.parse_tuple_type_annotation()?,
            _ => {
                self.error_at_peek_with_help(
                    ts::type_expected(),
                    vec![
                        "write a type here, such as `number`, `string[]` or `{ name: T }`"
                            .to_string(),
                    ],
                );
                return None;
            }
        };
        // Array suffixes nest boxed annotations without recursing, so each one
        // spends the recursive grammar budget to keep the chain's drop bounded.
        let mut array_suffixes = 0usize;
        // As in TypeScript, a line break ends the type before `[`: in an object type,
        // `a: B` ⏎ `[k: string]: V` is a field followed by an index signature.
        while matches!(self.peek().kind, TokenKind::LeftBracket) && !self.line_break_before_peek() {
            array_suffixes += 1;
            if self.recursion_depth.saturating_add(array_suffixes) >= MAX_PARSE_DEPTH {
                self.stop_at_recursion_limit();
                return None;
            }
            let open = self.advance();
            if !matches!(self.peek().kind, TokenKind::RightBracket) {
                // `T[K]`, an indexed access type. The index is a whole type,
                // unions included.
                let index = self.parse_type_annotation()?;
                if !matches!(self.peek().kind, TokenKind::RightBracket) {
                    self.error_at_with_help(
                        open.span,
                        ts::token_expected("]"),
                        vec![
                            "an indexed access type is written `T[\"name\"]`, an array type `T[]`"
                                .to_string(),
                        ],
                    );
                    return None;
                }
                let close = self.advance();
                let span = self.span(ty.span.start, close.span.end);
                ty = TypeAnnotation {
                    kind: TypeAnnotationKind::IndexedAccess {
                        object: Box::new(ty),
                        index: Box::new(index),
                    },
                    span,
                };
                continue;
            }
            let close = self.advance();
            let span = self.span(ty.span.start, close.span.end);
            ty = TypeAnnotation {
                kind: TypeAnnotationKind::Array(Box::new(ty)),
                span,
            };
        }
        Some(ty)
    }

    /// `readonly T[]` or `readonly [A, B]`. The operand binds like `keyof`'s, so
    /// `readonly T[][]` is a readonly array of mutable arrays and
    /// `readonly T[] | null` a union with a readonly member.
    fn parse_readonly_type(&mut self, type_pos: TypePos) -> Option<TypeAnnotation> {
        let kw = self.advance();
        let opens_group = matches!(self.peek().kind, TokenKind::LeftParen);
        let operand = self.parse_type_array(type_pos)?;
        // `readonly (T[])` is rejected as TypeScript rejects it: the operand must be
        // written as an array or tuple type, not grouped into one.
        let grouped = opens_group
            && matches!(
                self.pos
                    .checked_sub(1)
                    .and_then(|index| self.tokens.get(index))
                    .map(|token| &token.kind),
                Some(TokenKind::RightParen)
            );
        if grouped
            || !matches!(
                operand.kind,
                TypeAnnotationKind::Array(_) | TypeAnnotationKind::Tuple(_)
            )
        {
            self.error_at_with_help(
                kw.span,
                ts::readonly_type_operand(),
                vec![
                    "write `readonly T[]` or `readonly [A, B]`; to protect an object's \
                     properties, mark each one `readonly` instead"
                        .to_string(),
                ],
            );
            return Some(operand);
        }
        let span = self.span(kw.span.start, operand.span.end);
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Readonly(Box::new(operand)),
            span,
        })
    }

    /// In type position `(` is ambiguous: a function type's parameter list, or a
    /// grouping paren the postfix `[]` / `|` then composes with. Decided by what the
    /// parens *contain*, not by what follows them — a trailing `=>` can belong to an
    /// enclosing arrow function's body (`(): (string | null) => null`), so looking
    /// past the `)` would read that return type as a parameter list. The exception is
    /// `(T)` / `(T, U)`, spelled identically either way, which only a trailing `=>`
    /// can break.
    ///
    /// Empty parens count as a parameter list: `()` groups nothing, so the
    /// function-type parse's "expected `=>`" is the message that names the fix.
    fn paren_at_opens_function_type(&self, index: usize, type_pos: TypePos) -> bool {
        let after = |offset: usize| self.tokens.get(index + offset).map(|t| &t.kind);
        match (after(1), after(2)) {
            // Only a parameter list is empty or starts with a rest element.
            (Some(TokenKind::RightParen | TokenKind::DotDotDot), _) => true,
            // A named, annotated parameter — no type starts this way.
            (Some(TokenKind::Identifier), Some(TokenKind::Colon | TokenKind::Question)) => true,
            // `(T)` and `(T, U)` are spelled exactly like a grouped type. v1
            // rejects bare parameter names, and a trailing `=>` is the only sign
            // the writer meant one — routing those to the function-type parse
            // keeps its "params require named annotations" message reachable in
            // declaration position (`type F = (T) => R`). In an arrow's *return*
            // annotation the trailing `=>` is the body's, so `(): (T) => x` loses
            // that message and falls back to the expression parse; dropping the
            // redundant parens is the fix there.
            (Some(TokenKind::Identifier), Some(TokenKind::Comma | TokenKind::RightParen)) => {
                type_pos == TypePos::Anywhere
                    && self.index_after_matching_paren(index).is_some_and(|i| {
                        matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Arrow))
                    })
            }
            // Anything else can only begin a type, so the parens group.
            _ => false,
        }
    }

    /// Parse a `(` the contents rule called a group. If that fails and a `=>` follows
    /// the matching `)`, the author was writing a function type after all — a typo in
    /// its parameter list is what made it look like a group — so re-parse that way to
    /// recover the diagnostic naming the parameter rule instead of a stray-`)` error.
    fn parse_grouped_or_function_type(&mut self) -> Option<TypeAnnotation> {
        let open = self.pos;
        let diagnostics_before = self.diagnostics.len();
        if let Some(ty) = self.parse_grouped_type_annotation() {
            return Some(ty);
        }
        let arrow_follows = self
            .index_after_matching_paren(open)
            .is_some_and(|i| matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Arrow)));
        if !arrow_follows {
            return None;
        }
        self.pos = open;
        self.diagnostics.truncate(diagnostics_before);
        self.parse_function_type_annotation()
    }

    /// A parenthesized type is its inner type — the parens only group, so no node
    /// records them. The span covers them so a diagnostic points at what was written.
    fn parse_grouped_type_annotation(&mut self) -> Option<TypeAnnotation> {
        let open = self.advance();
        let inner = self.parse_type_annotation()?;
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["a parenthesized type ends with `)`: `(A | B)[]`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        Some(TypeAnnotation {
            span: self.span(open.span.start, close.span.end),
            ..inner
        })
    }

    /// `<T extends C>(x: T) => T`: a function type with its own type parameters.
    fn parse_generic_function_type_annotation(&mut self) -> Option<TypeAnnotation> {
        let start = self.peek().span.start;
        let generics = self.parse_generic_param_list()?;
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a function type names its parameters: `<T>(a: A, b: B) => R`".to_string()],
            );
            return None;
        }
        let mut function = self.parse_function_type_annotation()?;
        if let TypeAnnotationKind::Function { generics: own, .. } = &mut function.kind {
            *own = generics;
        }
        function.span = self.span(start, function.span.end);
        Some(function)
    }

    // Param names are required — bare `(T, U) => R` is rejected.
    fn parse_function_type_annotation(&mut self) -> Option<TypeAnnotation> {
        let open = self.advance();
        let params = self.parse_function_type_params()?;
        if !matches!(self.peek().kind, TokenKind::Arrow) {
            self.error_at_peek_with_help(
                ts::token_expected("=>"),
                vec!["a function type is written `(a: A, b: B) => R`".to_string()],
            );
            return None;
        }
        self.advance();
        let return_type = self.parse_type_annotation()?;
        let end = return_type.span.end;
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Function {
                generics: Default::default(),
                params,
                return_type: Box::new(return_type),
            },
            span: self.span(open.span.start, end),
        })
    }

    /// The `(…)` of a function type, its `(` already consumed and its `)` consumed here.
    /// Shared with a type literal's method members, which spell the same parameter list
    /// before a `:` rather than a `=>`.
    fn parse_function_type_params(&mut self) -> Option<Vec<TypeAnnotationField>> {
        let mut params: Vec<TypeAnnotationField> = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            loop {
                let rest = if matches!(self.peek().kind, TokenKind::DotDotDot) {
                    self.advance();
                    true
                } else {
                    false
                };
                let name_tok = self.expect_binding_identifier(
                    if rest {
                        ts::identifier_expected
                    } else {
                        ts::parameter_declaration_expected
                    },
                    if rest {
                        "name the rest parameter after `...`: `...rest: T[]`"
                    } else {
                        "a function type names its parameters: `(a: A, b: B) => R`"
                    },
                )?;
                let name = self.ident_from_token(&name_tok);
                let optional = self.parse_parameter_optional(rest, false)?;
                if !matches!(self.peek().kind, TokenKind::Colon) {
                    if rest {
                        self.error_at_peek_with_help(
                            ts::rest_parameter_implicitly_any(&name.name),
                            vec![format!(
                                "write the type of an array: `(...{}: T[]) => R`",
                                name.name
                            )],
                        );
                    } else {
                        self.error_at_peek_with_help(
                            ts::token_expected(":"),
                            vec![
                                "a function type gives each parameter a name and a type: `(a: \
                                 A, b: B) => R`"
                                    .to_string(),
                            ],
                        );
                    }
                    return None;
                }
                self.advance();
                let ty = self.parse_type_annotation()?;
                if rest && !is_rest_array_annotation(&ty) {
                    self.error_at_with_help(
                        ty.span,
                        ts::rest_parameter_not_array(),
                        vec!["write the type of an array: `...items: T[]`".to_string()],
                    );
                    return None;
                }
                if matches!(self.peek().kind, TokenKind::Equals) {
                    if rest {
                        self.error_rest_parameter_default();
                    } else {
                        self.error_at_peek_with_help(
                            ts::parameter_initializer_outside_implementation(),
                            vec![
                                "remove the default value: only a function with a body has one"
                                    .to_string(),
                            ],
                        );
                    }
                    return None;
                }
                params.push(TypeAnnotationField {
                    name,
                    ty,
                    optional,
                    readonly: false,
                    rest,
                    method: false,
                });
                match self.peek().kind {
                    TokenKind::Comma => {
                        if rest {
                            let comma = self.advance();
                            self.error_at_with_help(
                                comma.span,
                                ts::rest_parameter_must_be_last(),
                                vec![
                                    "move the rest parameter to the end of the list: it takes \
                                     every argument that is left"
                                        .to_string(),
                                ],
                            );
                            return None;
                        }
                        self.advance();
                        if matches!(self.peek().kind, TokenKind::RightParen) {
                            break;
                        }
                    }
                    TokenKind::RightParen => break,
                    _ => {
                        self.error_at_peek_with_help(
                            ts::token_expected(","),
                            vec![
                                "parameters are written `(a: A, b: B)`: write `,` between two \
                                 and `)` after the last"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                }
            }
            self.check_parameter_order(params.iter().map(ParamOrder::of_field));
        }
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["parameters are written `(a: A, b: B)`".to_string()],
            );
            return None;
        }
        self.advance();
        Some(params)
    }

    fn parse_tuple_type_annotation(&mut self) -> Option<TypeAnnotation> {
        let open = self.advance();
        if matches!(self.peek().kind, TokenKind::RightBracket) {
            let close = self.peek().span;
            self.error_at(
                self.span(open.span.start, close.end),
                "tuple types must have at least one element",
            );
            return None;
        }
        let mut elements: Vec<TypeAnnotation> = Vec::new();
        loop {
            if matches!(self.peek().kind, TokenKind::DotDotDot) {
                self.error_at_with_help(
                    self.peek().span,
                    "rest elements in tuple types are not supported",
                    vec!["use an array type `T[]` for a list of varying length".to_string()],
                );
                return None;
            }
            // Labels may be mixed with unlabeled elements, as TypeScript allows
            // since 5.2.
            let label = self.skip_tuple_element_label();
            let mut ty = self.parse_type_annotation()?;
            let suffix_optional = matches!(self.peek().kind, TokenKind::Question);
            if suffix_optional && label != TupleElementLabel::None {
                self.error_at_peek_with_help(
                    ts::optional_labeled_element(),
                    vec!["write `name?: T` instead of `name: T?`".to_string()],
                );
                return None;
            }
            let optional = label == TupleElementLabel::Optional || suffix_optional;
            if optional {
                let end = if suffix_optional {
                    self.advance().span.end
                } else {
                    ty.span.end
                };
                let span = self.span(ty.span.start, end);
                ty = TypeAnnotation {
                    kind: TypeAnnotationKind::Optional(Box::new(ty)),
                    span,
                };
            } else if elements
                .iter()
                .any(|element| matches!(element.kind, TypeAnnotationKind::Optional(_)))
            {
                self.error_at_with_help(
                    ty.span,
                    ts::required_element_after_optional(),
                    vec![
                        "make this element optional too (`T?`), or move it before the optional \
                         ones"
                            .to_string(),
                    ],
                );
                return None;
            }
            elements.push(ty);
            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                    if matches!(self.peek().kind, TokenKind::RightBracket) {
                        break;
                    }
                }
                TokenKind::RightBracket => break,
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![
                            "a tuple type is written `[A, B]`: write `,` between two elements \
                             and `]` after the last"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek_with_help(
                ts::token_expected("]"),
                vec!["a tuple type ends with `]`: `[A, B]`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Tuple(elements),
            span: self.span(open.span.start, close.span.end),
        })
    }

    /// Labels document positions; retain only whether the label was optional.
    fn skip_tuple_element_label(&mut self) -> TupleElementLabel {
        if !is_property_name(&self.peek().kind) {
            return TupleElementLabel::None;
        }
        match self.peek_at(1).kind {
            TokenKind::Colon => {
                self.advance();
                self.advance();
                TupleElementLabel::Required
            }
            TokenKind::Question if matches!(self.peek_at(2).kind, TokenKind::Colon) => {
                self.advance();
                self.advance();
                self.advance();
                TupleElementLabel::Optional
            }
            _ => TupleElementLabel::None,
        }
    }

    /// `[]` or `[]: V` — an index signature with no parameter, which TypeScript
    /// reads and rejects.
    fn peek_is_parameterless_index_signature(&self) -> bool {
        matches!(self.peek().kind, TokenKind::LeftBracket)
            && matches!(self.peek_at(1).kind, TokenKind::RightBracket)
    }

    /// Diagnoses and skips a parameterless index signature (see
    /// `peek_is_parameterless_index_signature`) so the members after it still parse.
    /// `member_start` is where the member begins, at a `readonly` modifier if any.
    fn skip_parameterless_index_signature(&mut self, member_start: u32) -> Option<()> {
        self.advance();
        let close = self.advance();
        self.error_at_with_help(
            self.span(member_start, close.span.end),
            ts::index_signature_needs_one_parameter(),
            vec!["write `[key: string]: V`".to_string()],
        );
        if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            self.parse_type_annotation()?;
        }
        Some(())
    }

    fn parse_template_type(&mut self, text: String) -> Option<TypeAnnotation> {
        let head = self.advance();
        let mut parts = vec![text];
        let mut substitutions = Vec::new();
        loop {
            substitutions.push(self.parse_type_annotation()?);
            let token = self.advance();
            match token.kind {
                TokenKind::TemplateMiddle(text) => parts.push(text),
                TokenKind::TemplateTail(text) => {
                    parts.push(text);
                    return Some(TypeAnnotation {
                        kind: TypeAnnotationKind::TemplateLiteral {
                            parts,
                            substitutions,
                        },
                        span: self.span(head.span.start, token.span.end),
                    });
                }
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected("}"),
                        vec![
                            "a template type continues after each `${T}` and ends with a backquote"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
    }

    fn parse_index_signature(&mut self, readonly: bool) -> Option<crate::IndexSignatureAnnotation> {
        let open = self.advance();
        let parameter = self.expect_property_ident(
            ts::identifier_expected,
            "an index signature is written `[key: string]: T`",
        )?;
        self.reject_eval_or_arguments(parameter.span);
        if !matches!(self.peek().kind, TokenKind::Colon) {
            self.error_at_peek_with_help(
                ts::token_expected(":"),
                vec!["an index signature is written `[key: string]: T`".to_string()],
            );
            return None;
        }
        self.advance();
        let key = self.parse_type_annotation()?;
        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek_with_help(
                ts::token_expected("]"),
                vec!["an index signature is written `[key: string]: T`".to_string()],
            );
            return None;
        }
        self.advance();
        if !matches!(self.peek().kind, TokenKind::Colon) {
            self.error_at_peek_with_help(
                ts::token_expected(":"),
                vec![
                    "an index signature gives the type of its values: `[key: string]: T`"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();
        let value = self.parse_type_annotation()?;
        Some(crate::IndexSignatureAnnotation {
            key,
            span: self.span(open.span.start, value.span.end),
            value,
            readonly,
        })
    }

    fn parse_object_type_annotation(&mut self) -> Option<TypeAnnotation> {
        let open = self.advance();
        if matches!(self.peek().kind, TokenKind::LeftParen | TokenKind::LessThan) {
            // A type literal containing just a call signature is a function type.
            let mut signature = self.parse_type_literal_signature(
                open.span.start,
                ts::call_signature_implicit_any_return,
            )?;
            self.finish_type_member(signature.span.end)?;
            if !matches!(self.peek().kind, TokenKind::RightBrace) {
                self.error_at_peek(
                    "additional members in a callable type literal require an interface",
                );
                return None;
            }
            let close = self.advance();
            signature.span = self.span(open.span.start, close.span.end);
            return Some(signature);
        }
        let mut fields: Vec<TypeAnnotationField> = Vec::new();
        let mut indexes = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RightBrace | TokenKind::Eof)
            && !self.peek_starts_top_level_item()
        {
            let member_start = self.peek().span.start;
            let readonly = self.eat_readonly_property_modifier();
            if self.peek_is_parameterless_index_signature() {
                self.skip_parameterless_index_signature(member_start)?;
            } else if self.peek_is_construct_signature() {
                self.reject_construct_signature()?;
            } else if matches!(self.peek().kind, TokenKind::LeftBracket) {
                indexes.push(self.parse_index_signature(readonly)?);
            } else {
                let field = self.parse_object_type_field(readonly, member_start)?;
                if let Some(existing) = fields.iter().find(|f| f.name.name == field.name.name) {
                    self.diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        span: field.name.span,
                        message: ts::duplicate_identifier(&field.name.name),
                        help: vec![],
                        notes: vec![(existing.name.span, "first defined here".into())],
                    });
                }
                fields.push(field);
            }
            self.finish_type_member(self.prev_token_end())?;
        }
        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec!["an object type ends with `}`: `{ name: T; other?: T }`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Object { indexes, fields },
            span: self.span(open.span.start, close.span.end),
        })
    }

    /// A declaration or an `import` statement: what a top-level item starts with.
    /// `import(…)` and `import.meta` are expressions, not statements.
    fn peek_starts_top_level_item(&self) -> bool {
        let import_statement = matches!(self.peek().kind, TokenKind::Import)
            && matches!(
                self.peek_at(1).kind,
                TokenKind::LeftBrace
                    | TokenKind::Star
                    | TokenKind::Identifier
                    | TokenKind::StringLiteral(_)
            );
        import_statement || self.peek_starts_declaration()
    }

    /// Whether the next tokens start a declaration (`function f`, `class C`, `type T`,
    /// …, optionally after `export`, `declare`, `async` or `abstract`) or an export
    /// statement (`export {`, `export *`, `export default`), which no type or class
    /// member can: a keyword is a member name only before `:`, `?` or `(`. A member
    /// list that reaches one was left unclosed, so it stops there and leaves the
    /// declaration to be parsed.
    fn peek_starts_declaration(&self) -> bool {
        if matches!(self.peek().kind, TokenKind::Export)
            && matches!(
                self.peek_at(1).kind,
                TokenKind::Default | TokenKind::LeftBrace | TokenKind::Star
            )
        {
            return true;
        }
        let mut offset = 0;
        while self.peek_at_is_declaration_modifier(offset) {
            offset += 1;
        }
        let declaration_keyword = matches!(
            self.peek_at(offset).kind,
            TokenKind::Function
                | TokenKind::Class
                | TokenKind::Let
                | TokenKind::Const
                | TokenKind::Enum
                | TokenKind::Interface
        ) || self.peek_at_is_word(offset, "type");
        declaration_keyword && matches!(self.peek_at(offset + 1).kind, TokenKind::Identifier)
    }

    /// `export`, `declare`, `async` or `abstract` before a declaration keyword.
    fn peek_at_is_declaration_modifier(&self, offset: usize) -> bool {
        matches!(self.peek_at(offset).kind, TokenKind::Export)
            || ["declare", "async", "abstract"]
                .iter()
                .any(|word| self.peek_at_is_word(offset, word))
    }

    /// `new (params): T` or `new <T>(params): T` inside a type literal: a construct
    /// signature, which TypeScript reads where it would otherwise see a method named
    /// `new`. A quoted `"new"()`, an optional `new?()` and a field `new: T` are
    /// ordinary members, as in TypeScript.
    fn peek_is_construct_signature(&self) -> bool {
        matches!(self.peek().kind, TokenKind::New)
            && matches!(
                self.peek_at(1).kind,
                TokenKind::LeftParen | TokenKind::LessThan
            )
    }

    /// The rest of a call or construct signature after its `(`: the parameters
    /// and `: ret`. `untyped` is the sentence for one with no return type.
    fn parse_interface_signature_tail(
        &mut self,
        untyped: fn() -> String,
    ) -> Option<(Vec<crate::ParamDecl>, crate::TypeAnnotation)> {
        let params = self.parse_param_list(false)?;
        self.advance();
        if !matches!(self.peek().kind, TokenKind::Colon) {
            self.error_at_peek_with_help(
                untyped(),
                vec![
                    "write the type it returns: `(…): T`, with `void` where it returns nothing"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();
        let return_type = self.parse_type_annotation()?;
        Some((params, return_type))
    }

    /// Only interfaces declare construct signatures, so one in a type literal (see
    /// `peek_is_construct_signature`) is diagnosed, then skipped rather than misread
    /// as a method named `new`.
    fn reject_construct_signature(&mut self) -> Option<()> {
        let keyword = self.advance();
        self.error_at_with_help(
            keyword.span,
            "construct signatures are not supported in object types",
            vec![
                "declare an `interface` with the `new (…)` signature, or pass a factory \
                 function such as `() => T`"
                    .to_string(),
            ],
        );
        if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?;
        }
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a construct signature is written `new <T>(a: A): R;`".to_string()],
            );
            return None;
        }
        self.parse_type_literal_signature(
            keyword.span.start,
            ts::construct_signature_implicit_any_return,
        )?;
        Some(())
    }

    /// `name: T`, `name?: T` or the method signature `name(params): T`.
    fn parse_object_type_field(
        &mut self,
        readonly: bool,
        member_start: u32,
    ) -> Option<TypeAnnotationField> {
        let name = self.expect_property_ident(
            ts::property_or_signature_expected,
            "an object type is written `{ name: T; other?: T; method(a: A): R }`",
        )?;
        // `name?: T` — omittable at construction; reads widen to `T | undefined`.
        let optional = matches!(self.peek().kind, TokenKind::Question);
        if optional {
            self.advance();
        }
        let method = matches!(self.peek().kind, TokenKind::LeftParen | TokenKind::LessThan);
        let ty = if method {
            if readonly {
                self.reject_readonly_modifier(self.readonly_modifier_span(member_start));
            }
            self.parse_type_literal_signature(name.span.start, || {
                ts::implicit_any_return(&name.name, "any")
            })?
        } else {
            if !matches!(self.peek().kind, TokenKind::Colon) {
                self.error_at_peek_with_help(
                    ts::token_expected(":"),
                    vec![
                        "a field of a type is written `name: T;`, or `name?: T;` for one that \
                         may be left out"
                            .to_string(),
                    ],
                );
                return None;
            }
            self.advance();
            self.parse_type_annotation()?
        };
        Some(TypeAnnotationField {
            name,
            ty,
            optional,
            readonly,
            rest: false,
            method,
        })
    }

    /// Parse the function type of a method or anonymous call signature, starting
    /// at its type parameters or opening parenthesis.
    /// `untyped` is the sentence for one with no return type.
    fn parse_type_literal_signature(
        &mut self,
        start: u32,
        untyped: impl FnOnce() -> String,
    ) -> Option<TypeAnnotation> {
        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a method of a type is written `name<T>(a: A): R;`".to_string()],
            );
            return None;
        }
        self.advance();
        let params = self.parse_function_type_params()?;
        if !matches!(self.peek().kind, TokenKind::Colon) {
            self.error_at_peek_with_help(
                untyped(),
                vec![
                    "write the return type: `method(a: A): R;`, with `void` when it returns \
                     nothing"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();
        let return_type = self.parse_type_annotation()?;
        let end = return_type.span.end;
        Some(TypeAnnotation {
            kind: TypeAnnotationKind::Function {
                generics,
                params,
                return_type: Box::new(return_type),
            },
            span: self.span(start, end),
        })
    }

    /// An identifier that names a binding or a type, which rejects the words strict
    /// mode reserves (see [`STRICT_MODE_RESERVED_WORDS`]).
    fn expect_identifier(&mut self, message: fn() -> String, help: &str) -> Option<Token> {
        let tok = self.expect_identifier_name(message, help)?;
        self.reject_strict_mode_reserved_word(&tok);
        Some(tok)
    }

    /// The name a variable, parameter, function or `catch` binds. Strict mode also
    /// forbids `eval` and `arguments` there, though not as a class, enum or type
    /// name (TypeScript's TS1100 covers the same positions).
    fn expect_binding_identifier(&mut self, message: fn() -> String, help: &str) -> Option<Token> {
        let tok = self.expect_identifier(message, help)?;
        self.reject_eval_or_arguments(tok.span);
        Some(tok)
    }

    /// An identifier in a position where strict mode's reserved words are allowed: an
    /// enum member, a property, or the name an import specifier refers to.
    fn expect_identifier_name(&mut self, message: fn() -> String, help: &str) -> Option<Token> {
        if matches!(self.peek().kind, TokenKind::Identifier) {
            return Some(self.advance());
        }
        if is_reserved_identifier_word(&self.peek().kind) {
            let tok = self.advance();
            let keyword = &self.source[tok.span.start as usize..tok.span.end as usize];
            self.error_at_with_help(
                tok.span,
                ts::reserved_word_as_identifier(keyword),
                vec![format!(
                    "rename it, for example: `{}`",
                    reserved_keyword_rename_example(keyword)
                )],
            );
            return None;
        }
        self.error_at_peek_with_help(message(), vec![help.to_string()]);
        None
    }

    /// Reports a binding named by a word strict mode reserves. Parsing continues
    /// with the name: nothing else about it is wrong.
    fn reject_strict_mode_reserved_word(&mut self, tok: &Token) {
        let word = &self.source[tok.span.start as usize..tok.span.end as usize];
        if !STRICT_MODE_RESERVED_WORDS.contains(&word) {
            return;
        }
        self.error_at_with_help(
            tok.span,
            ts::reserved_word_in_module(word),
            vec![format!(
                "rename it, for example: `{}`",
                reserved_keyword_rename_example(word)
            )],
        );
    }

    /// Reports a binding named `eval` or `arguments`. Parsing continues with the
    /// name: nothing else about it is wrong.
    fn reject_eval_or_arguments(&mut self, span: Span) {
        let word = &self.source[span.start as usize..span.end as usize];
        if !matches!(word, "eval" | "arguments") {
            return;
        }
        self.error_at_with_help(
            span,
            ts::invalid_use_in_strict_mode(word),
            vec![format!(
                "rename it, for example: `{}`",
                reserved_keyword_rename_example(word)
            )],
        );
    }

    fn ident_from_token(&self, tok: &Token) -> Ident {
        Ident {
            name: self.source[tok.span.start as usize..tok.span.end as usize].to_string(),
            span: tok.span,
        }
    }

    fn property_ident_from_token(&self, tok: &Token) -> Ident {
        if let TokenKind::StringLiteral(s) = &tok.kind {
            Ident {
                name: s.clone(),
                span: tok.span,
            }
        } else if let TokenKind::NumberLiteral(value) = &tok.kind {
            Ident {
                name: crate::runtime::number::format_number_js(*value),
                span: tok.span,
            }
        } else {
            self.ident_from_token(tok)
        }
    }

    fn expect_property_name(&mut self, message: fn() -> String, help: &str) -> Option<Token> {
        if !is_property_name(&self.peek().kind) {
            self.error_at_peek_with_help(message(), vec![help.to_string()]);
            return None;
        }
        Some(self.advance())
    }

    fn expect_property_ident(&mut self, message: fn() -> String, help: &str) -> Option<Ident> {
        if !is_property_name(&self.peek().kind)
            && !matches!(
                self.peek().kind,
                TokenKind::StringLiteral(_) | TokenKind::NumberLiteral(_)
            )
        {
            self.error_at_peek_with_help(message(), vec![help.to_string()]);
            return None;
        }
        let tok = self.advance();
        Some(self.property_ident_from_token(&tok))
    }

    /// The span of a `readonly` modifier that [`Parser::eat_readonly_property_modifier`]
    /// consumed at `member_start`.
    fn readonly_modifier_span(&self, member_start: u32) -> Span {
        self.span(member_start, member_start + "readonly".len() as u32)
    }

    /// Reports `readonly` on a method, accessor or method signature, as TypeScript
    /// does (TS1024). Parsing continues: the modifier changes nothing else.
    fn reject_readonly_modifier(&mut self, span: Span) {
        self.error_at_with_help(
            span,
            ts::readonly_modifier_misplaced(),
            vec!["remove `readonly`".to_string()],
        );
    }

    fn eat_readonly_property_modifier(&mut self) -> bool {
        if self.peek_identifier_text_is("readonly")
            && !self.line_break_after_peek()
            && (self.peek_starts_property_after_readonly()
                || matches!(self.peek_at(1).kind, TokenKind::LeftBracket))
        {
            self.advance();
            return true;
        }
        false
    }

    fn peek_starts_property_after_readonly(&self) -> bool {
        let name = &self.peek_at(1).kind;
        let after_name = &self.peek_at(2).kind;
        let after_optional = &self.peek_at(3).kind;
        // A member starts its type with `:`, or its parameter list with `(` — otherwise
        // `readonly` is the member's own name.
        let starts_member_type =
            |kind: &TokenKind| matches!(kind, TokenKind::Colon | TokenKind::LeftParen);
        (is_property_name(name) || matches!(name, TokenKind::StringLiteral(_)))
            && (starts_member_type(after_name)
                || matches!(after_name, TokenKind::Question) && starts_member_type(after_optional))
    }

    /// `as` and `satisfies`, which lex as identifiers but continue an expression.
    fn peek_at_is_binary_word(&self, offset: usize) -> bool {
        self.peek_at_is_word(offset, "as") || self.peek_at_is_word(offset, "satisfies")
    }

    /// Whether the next token names `constructor`, bare or quoted.
    fn peek_names_constructor(&self) -> bool {
        if self.peek_identifier_text_is("constructor") {
            return true;
        }
        matches!(self.peek().kind, TokenKind::StringLiteral(_))
            && self.property_ident_from_token(self.peek()).name == "constructor"
    }

    fn peek_identifier_text_is(&self, expected: &str) -> bool {
        self.token_is_word(self.peek(), expected)
    }

    fn peek_at_is_word(&self, offset: usize, expected: &str) -> bool {
        self.token_is_word(self.peek_at(offset), expected)
    }

    fn token_is_word(&self, tok: &Token, expected: &str) -> bool {
        matches!(tok.kind, TokenKind::Identifier)
            && &self.source[tok.span.start as usize..tok.span.end as usize] == expected
    }

    /// `delete` is lexed as an identifier: `map.delete(k)`, a `delete()` method and
    /// `submilli:http`'s `delete(url)` function all use the name. So it is the
    /// operator only when an operand that can't be an argument list follows it, and
    /// `delete (o.x)` stays a call. `as` and `satisfies` are lexed as identifiers too:
    /// `delete as unknown` casts the function value, while `delete as.x` deletes from a
    /// binding named `as`.
    fn at_delete_operator(&self) -> bool {
        if !self.peek_identifier_text_is("delete") {
            return false;
        }
        if !matches!(
            self.peek_at(1).kind,
            TokenKind::Identifier | TokenKind::This
        ) {
            return false;
        }
        let next_is_cast_keyword =
            self.peek_at_is_word(1, "as") || self.peek_at_is_word(1, "satisfies");
        !next_is_cast_keyword || cannot_start_type(&self.peek_at(2).kind)
    }

    /// `type X …` commits to a type-alias declaration only when followed by an
    /// identifier, mirroring TypeScript; `type = 5`, `type;`, `type(x)` stay
    /// expression statements over a binding named `type`.
    fn at_type_alias_head(&self) -> bool {
        self.peek_identifier_text_is("type")
            && matches!(self.peek_at(1).kind, TokenKind::Identifier)
    }

    /// Assignment is the lowest-precedence expression and right-associative:
    /// `a = b = c` assigns `c` to both, and yields it.
    fn parse_expression(&mut self) -> Option<ExprId> {
        self.with_recursion_limit(Self::parse_expression_inner)
    }

    fn parse_expression_inner(&mut self) -> Option<ExprId> {
        let written = self.parse_conditional()?;
        let shift_assignment = self.peek_shift().filter(|shift| shift.assignment);
        if !is_assign_lookahead(&self.peek().kind) && shift_assignment.is_none() {
            return Some(written);
        }
        let target_span = parse_arena_result(self.ast.try_expr(written), &mut self.fatal)?.span;
        let target = self.assignment_target(written)?;
        let op_tok = self.advance();
        let mut op_span = op_tok.span;
        let op = if let Some(ShiftToken { op, tokens, .. }) = shift_assignment {
            for _ in 1..tokens {
                op_span.end = self.advance().span.end;
            }
            Some(op)
        } else {
            compound_op_for_token(&op_tok.kind)
        };
        let value = self.parse_expression()?;
        let value_span = parse_arena_result(self.ast.try_expr(value), &mut self.fatal)?.span;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Assign {
                    target,
                    op,
                    op_span,
                    value,
                },
                span: self.span(target_span.start, value_span.end),
            }),
            &mut self.fatal,
        )
    }

    /// The binding, field, or element `written` names, through any parentheses:
    /// `(a) = 1` assigns `a`, as in JavaScript.
    fn assignment_target(&mut self, written: ExprId) -> Option<ExprId> {
        let mut target = written;
        while let ExprKind::Paren(inner) =
            parse_arena_result(self.ast.try_expr(target), &mut self.fatal)?.kind
        {
            target = inner;
        }
        if matches!(
            parse_arena_result(self.ast.try_expr(target), &mut self.fatal)?.kind,
            ExprKind::Identifier(_) | ExprKind::FieldAccess { .. } | ExprKind::IndexAccess { .. }
        ) {
            return Some(target);
        }
        let destructures = matches!(
            parse_arena_result(self.ast.try_expr(target), &mut self.fatal)?.kind,
            ExprKind::ArrayLiteral { .. } | ExprKind::ObjectLiteral { .. }
        );
        let error_span = parse_arena_result(self.ast.try_expr(written), &mut self.fatal)?.span;
        if destructures {
            self.error_at_with_help(
                error_span,
                "destructuring is supported only in declarations and parameters",
                vec![
                    "destructure into new names with `const`, or assign each variable on its own"
                        .to_string(),
                ],
            );
            return None;
        }
        self.error_at_with_help(
            error_span,
            ts::assignment_target_not_a_reference(),
            vec![
                "assign to a variable, a field (`o.f = …`), or an element (`a[i] = …`)".to_string(),
            ],
        );
        None
    }

    fn parse_conditional(&mut self) -> Option<ExprId> {
        self.reject_async_modifier();
        if self.is_arrow_start() {
            return self.parse_arrow();
        }
        let cond = self.parse_binary(0)?;
        // Ternary sits below every binary op; right-associative.
        if !matches!(self.peek().kind, TokenKind::Question) {
            return Some(cond);
        }
        self.advance();
        let then_ = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::Colon) {
            self.error_at_peek_with_help(
                ts::token_expected(":"),
                vec!["const x = cond ? then : else;".to_string()],
            );
            return None;
        }
        self.advance();
        let else_ = self.parse_expression()?;
        let cond_span = parse_arena_result(self.ast.try_expr(cond), &mut self.fatal)?.span;
        let else_span = parse_arena_result(self.ast.try_expr(else_), &mut self.fatal)?.span;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Ternary { cond, then_, else_ },
                span: self.span(cond_span.start, else_span.end),
            }),
            &mut self.fatal,
        )
    }

    fn is_arrow_start(&self) -> bool {
        match self.peek().kind {
            TokenKind::Identifier => matches!(self.peek_at(1).kind, TokenKind::Arrow),
            TokenKind::LeftParen => self.find_arrow_after_matching_paren(self.pos),
            TokenKind::LessThan => self.generic_arrow_at(self.pos),
            _ => false,
        }
    }

    /// Whether `<` at `start` opens a generic arrow's type parameters, `<T>(x:
    /// T) => x`, rather than a `<T>expr` cast: a name followed by `extends`, `,`
    /// or `>`, then a parenthesized parameter list and `=>`.
    fn generic_arrow_at(&self, start: usize) -> bool {
        if !matches!(
            self.tokens.get(start + 1).map(|t| &t.kind),
            Some(TokenKind::Identifier)
        ) || !matches!(
            self.tokens.get(start + 2).map(|t| &t.kind),
            Some(TokenKind::Extends | TokenKind::Comma | TokenKind::GreaterThan)
        ) {
            return false;
        }
        let Some(after) = self.scan_past_balanced(
            start,
            |k| matches!(k, TokenKind::LessThan),
            |k| matches!(k, TokenKind::GreaterThan),
        ) else {
            return false;
        };
        matches!(
            self.tokens.get(after).map(|t| &t.kind),
            Some(TokenKind::LeftParen)
        ) && self.find_arrow_after_matching_paren(after)
    }

    /// Reject an `async` that modifies a function, arrow or method, and keep a
    /// binding named `async` as it is.
    fn reject_async_modifier(&mut self) {
        if !self.peek_identifier_text_is("async") {
            return;
        }
        let modifies = match self.peek_at(1).kind {
            TokenKind::Function => true,
            // `async (x) => …`, not a call of a function named `async`.
            TokenKind::LeftParen => self.find_arrow_after_matching_paren(self.pos + 1),
            // `async x => …`, or a method `async run(…)` / `async run<T>(…)`.
            // `async in (o)` and `async as (T)` are operators on a binding named
            // `async`.
            ref name
                if is_property_name(name)
                    && !matches!(name, TokenKind::In)
                    && !self.peek_at_is_binary_word(1) =>
            {
                matches!(
                    self.peek_at(2).kind,
                    TokenKind::Arrow | TokenKind::LeftParen | TokenKind::LessThan
                )
            }
            _ => false,
        };
        if modifies {
            self.report_async_modifier();
        }
    }

    /// Reject an `async` that starts a class or object-literal method. A member's
    /// `async` is never a value an operator applies to, so `async *run`,
    /// `async in()` and `async "s"()` are methods too. After a line break,
    /// `async` is a member of its own, as in TypeScript.
    fn reject_async_member_modifier(&mut self) {
        if !self.peek_identifier_text_is("async") || self.line_break_after_peek() {
            return;
        }
        let modifies = match self.peek_at(1).kind {
            TokenKind::Star
            | TokenKind::LeftBracket
            | TokenKind::StringLiteral(_)
            | TokenKind::NumberLiteral(_) => true,
            ref name if is_property_name(name) => {
                matches!(
                    self.peek_at(2).kind,
                    TokenKind::LeftParen | TokenKind::LessThan
                )
            }
            _ => false,
        };
        if modifies {
            self.report_async_modifier();
        }
    }

    /// There are no promises here, so name the rewrite, then consume `async`
    /// and parse on as if it were absent: the body's `await`s are reported in
    /// the same run.
    fn report_async_modifier(&mut self) {
        let tok = self.advance();
        self.error_at_with_help(
            tok.span,
            "`async` functions are not supported",
            vec![
                "calls return their value directly: remove `async`, write the return type \
                 `T` instead of `Promise<T>`, and drop `await`"
                    .to_string(),
            ],
        );
    }

    /// `await` followed on the same line by an operand that cannot continue a
    /// binding named `await`: an identifier, a keyword, a literal or a template. `await(x)`
    /// and `await[i]` stay a call and an index; the typechecker names the fix if
    /// `await` then does not resolve. Calls are synchronous, so report it and
    /// parse on: the operand stays, and one run names every `await` in the program.
    fn reject_await_operator(&mut self) -> bool {
        if !self.peek_identifier_text_is("await") {
            return false;
        }
        let operand_starts = matches!(
            self.peek_at(1).kind,
            TokenKind::Identifier
                | TokenKind::This
                | TokenKind::Super
                | TokenKind::New
                | TokenKind::Function
                | TokenKind::StringLiteral(_)
                | TokenKind::NumberLiteral(_)
                | TokenKind::NullLiteral
                | TokenKind::BooleanLiteral(_)
                // A tagged template is not supported, so a template after `await`
                // can only be its operand.
                | TokenKind::TemplateHead(_)
                | TokenKind::TemplateNoSubstitution(_)
        ) && !self.peek_at_is_binary_word(1);
        if !operand_starts || self.line_break_after_peek() {
            return false;
        }
        let tok = self.advance();
        self.error_at_with_help(
            tok.span,
            "`await` is not supported",
            vec!["calls return their value directly: remove `await`".to_string()],
        );
        true
    }

    /// Index just past the `)` matching the `(` at `index`; `None` when the parens
    /// never balance. Pure lookahead — emits no diagnostics.
    fn index_after_matching_paren(&self, index: usize) -> Option<usize> {
        if !matches!(
            self.tokens.get(index).map(|t| &t.kind),
            Some(TokenKind::LeftParen)
        ) {
            return None;
        }
        self.scan_past_balanced(
            index,
            |k| matches!(k, TokenKind::LeftParen),
            |k| matches!(k, TokenKind::RightParen),
        )
    }

    fn find_arrow_after_matching_paren(&self, open: usize) -> bool {
        let Some(i) = self.index_after_matching_paren(open) else {
            return false;
        };
        let after_type = if matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Colon)) {
            match self.scan_past_type_annotation(i + 1, TypePos::ArrowReturn) {
                Some(p) => p,
                None => return false,
            }
        } else {
            i
        };
        matches!(
            self.tokens.get(after_type).map(|t| &t.kind),
            Some(TokenKind::Arrow),
        )
    }

    // Pure lookahead used only by the arrow-disambiguator. No diagnostics.
    // Must accept every form `parse_type_annotation` accepts: a form missing
    // here makes the disambiguator reject a valid arrow, so the expression
    // parser reports a misleading `expected expression` at the return type.
    // `arrow_return_type_scanner_matches_type_grammar` pins the two together.
    fn scan_past_type_annotation(&self, start: usize, type_pos: TypePos) -> Option<usize> {
        self.scan_past_type_annotation_at_depth(start, type_pos, 0)
    }

    fn scan_past_type_annotation_at_depth(
        &self,
        start: usize,
        type_pos: TypePos,
        depth: usize,
    ) -> Option<usize> {
        if depth >= MAX_PARSE_DEPTH {
            return None;
        }
        if matches!(
            self.tokens.get(start).map(|t| &t.kind),
            Some(TokenKind::Identifier)
        ) && self
            .tokens
            .get(start + 1)
            .is_some_and(|t| self.token_is_word(t, "is"))
        {
            return self.scan_past_type_annotation_at_depth(start + 2, type_pos, depth + 1);
        }
        if let (Some(first), Some(second)) = (self.tokens.get(start), self.tokens.get(start + 1))
            && self.starts_assertion(first, second)
        {
            if self
                .tokens
                .get(start + 2)
                .is_some_and(|t| self.token_is_word(t, "is"))
            {
                return self.scan_past_type_annotation_at_depth(start + 3, type_pos, depth + 1);
            }
            return Some(start + 2);
        }
        // Leading `|` (prettier's multiline union format).
        let start = if matches!(
            self.tokens.get(start).map(|t| &t.kind),
            Some(TokenKind::Pipe)
        ) {
            start + 1
        } else {
            start
        };
        let mut i = self.scan_past_single_type_member(start, type_pos, depth + 1)?;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Pipe)) {
            i = self.scan_past_single_type_member(i + 1, type_pos, depth + 1)?;
        }
        Some(i)
    }

    fn scan_past_single_type_member(
        &self,
        start: usize,
        type_pos: TypePos,
        depth: usize,
    ) -> Option<usize> {
        if depth >= MAX_PARSE_DEPTH {
            return None;
        }
        if self.is_contextual_type_operator(start, "keyof")
            || self.is_contextual_type_operator(start, "readonly")
        {
            return self.scan_past_single_type_member(start + 1, type_pos, depth + 1);
        }
        let mut i = start;
        match self.tokens.get(i)?.kind {
            TokenKind::Identifier | TokenKind::Void => {
                i += 1;
                while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Dot)) {
                    if !matches!(
                        self.tokens.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::Identifier)
                    ) {
                        return None;
                    }
                    i += 2;
                }
                if matches!(
                    self.tokens.get(i).map(|t| &t.kind),
                    Some(TokenKind::LessThan)
                ) {
                    i = self.scan_past_balanced(
                        i,
                        |k| matches!(k, TokenKind::LessThan),
                        |k| matches!(k, TokenKind::GreaterThan),
                    )?;
                }
            }
            TokenKind::NullLiteral
            | TokenKind::StringLiteral(_)
            | TokenKind::NumberLiteral(_)
            | TokenKind::BooleanLiteral(_) => {
                i += 1;
            }
            TokenKind::LeftBrace => {
                i = self.scan_past_balanced(
                    i,
                    |k| matches!(k, TokenKind::LeftBrace),
                    |k| matches!(k, TokenKind::RightBrace),
                )?;
            }
            TokenKind::LeftBracket => {
                i = self.scan_past_balanced(
                    i,
                    |k| matches!(k, TokenKind::LeftBracket),
                    |k| matches!(k, TokenKind::RightBracket),
                )?;
            }
            // `<T>(x: T) => T`: skip the type parameters, then the function type.
            TokenKind::LessThan => {
                i = self.scan_past_balanced(
                    i,
                    |k| matches!(k, TokenKind::LessThan),
                    |k| matches!(k, TokenKind::GreaterThan),
                )?;
                if !matches!(
                    self.tokens.get(i).map(|t| &t.kind),
                    Some(TokenKind::LeftParen)
                ) {
                    return None;
                }
                i = self.scan_past_balanced(
                    i,
                    |k| matches!(k, TokenKind::LeftParen),
                    |k| matches!(k, TokenKind::RightParen),
                )?;
                if !matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Arrow)) {
                    return None;
                }
                return self.scan_past_type_annotation_at_depth(
                    i + 1,
                    TypePos::Anywhere,
                    depth + 1,
                );
            }
            // Same `(`-disambiguation `parse_type_array` uses, and it has to agree:
            // a function type carries its own `=>`, so everything after it is the
            // return type and the scan ends with that. Grouping parens instead fall
            // through to the postfix `[]` loop below.
            TokenKind::LeftParen => {
                let is_function_type = self.paren_at_opens_function_type(i, type_pos);
                i = self.scan_past_balanced(
                    i,
                    |k| matches!(k, TokenKind::LeftParen),
                    |k| matches!(k, TokenKind::RightParen),
                )?;
                if is_function_type {
                    if !matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Arrow)) {
                        return None;
                    }
                    return self.scan_past_type_annotation_at_depth(
                        i + 1,
                        TypePos::Anywhere,
                        depth + 1,
                    );
                }
            }
            _ => return None,
        }
        while matches!(
            self.tokens.get(i).map(|t| &t.kind),
            Some(TokenKind::LeftBracket)
        ) {
            if matches!(
                self.tokens.get(i + 1).map(|t| &t.kind),
                Some(TokenKind::RightBracket)
            ) {
                i += 2;
                continue;
            }
            // `T[K]`: an indexed access type, whose index is a whole type.
            i = self.scan_past_type_annotation_at_depth(i + 1, TypePos::Anywhere, depth + 1)?;
            if !matches!(
                self.tokens.get(i).map(|t| &t.kind),
                Some(TokenKind::RightBracket)
            ) {
                return None;
            }
            i += 1;
        }
        Some(i)
    }

    // `start` must index the opening token; returns the index just past the
    // matching close, or None if the tokens run out first.
    fn scan_past_balanced(
        &self,
        start: usize,
        is_open: fn(&TokenKind) -> bool,
        is_close: fn(&TokenKind) -> bool,
    ) -> Option<usize> {
        // At most one unmatched opening per token: depth is bounded by the
        // token vector's length, so use its index type rather than a signed count.
        let mut depth: usize = 1;
        let mut i = start + 1;
        while i < self.tokens.len() && depth > 0 {
            let token = self.tokens.get(i)?;
            let kind = &token.kind;
            if is_open(kind) {
                depth += 1;
            } else if is_close(kind) {
                depth -= 1;
            } else if matches!(kind, TokenKind::Eof) {
                return None;
            }
            i += 1;
        }
        if depth == 0 { Some(i) } else { None }
    }

    fn parse_arrow(&mut self) -> Option<ExprId> {
        let start_span = self.peek().span;
        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            let generics = self.parse_generic_param_list()?;
            if !matches!(self.peek().kind, TokenKind::LeftParen) {
                self.error_at_peek_with_help(
                    ts::token_expected("("),
                    vec!["a generic arrow function is written `<T>(a: T): R => value`".to_string()],
                );
                return None;
            }
            generics
        } else {
            Vec::new()
        };

        let params = match self.peek().kind {
            TokenKind::Identifier => {
                let name_tok = self.advance();
                self.reject_eval_or_arguments(name_tok.span);
                let name = self.ident_from_token(&name_tok);
                vec![ParamDecl {
                    name,
                    ty: None,
                    default: None,
                    optional: false,
                    pattern: None,
                    rest: false,
                    modifiers: None,
                }]
            }
            TokenKind::LeftParen => {
                self.advance();
                let params = if matches!(self.peek().kind, TokenKind::RightParen) {
                    Vec::new()
                } else {
                    self.parse_arrow_param_list()?
                };
                if !matches!(self.peek().kind, TokenKind::RightParen) {
                    self.error_at_peek_with_help(
                        ts::token_expected(")"),
                        vec!["parameters are written `(a: A, b: B)`".to_string()],
                    );
                    return None;
                }
                self.advance();
                params
            }
            _ => return self.invariant_failure("is_arrow_start guarded the entry"),
        };

        let (return_type, type_predicate) = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            self.parse_predicate_or_return_type(TypePos::ArrowReturn)?
        } else {
            (None, None)
        };

        if !matches!(self.peek().kind, TokenKind::Arrow) {
            self.error_at_peek_with_help(
                ts::token_expected("=>"),
                vec![
                    "an arrow function is written `(a: A, b: B): R => value`, or with a body \
                     `(a: A) => { … }`"
                        .to_string(),
                ],
            );
            return None;
        }
        // Like TypeScript, the arrow still parses, so later errors keep their spans.
        if self.line_break_before_peek() {
            let arrow_span = self.peek().span;
            self.error_at_with_help(
                arrow_span,
                ts::line_terminator_before_arrow(),
                vec!["write `=>` on the line of the parameters' `)`".to_string()],
            );
        }
        self.advance();

        let (body, end_pos) = if matches!(self.peek().kind, TokenKind::LeftBrace) {
            let block = self.parse_block()?;
            let span = parse_arena_result(self.ast.try_stmt(block), &mut self.fatal)?.span;
            (ArrowBody::Block(block), span.end)
        } else {
            let expr = self.parse_expression()?;
            let span = parse_arena_result(self.ast.try_expr(expr), &mut self.fatal)?.span;
            (ArrowBody::Expr(expr), span.end)
        };

        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Arrow {
                    generics,
                    params,
                    return_type,
                    type_predicate,
                    body,
                },
                span: self.span(start_span.start, end_pos),
            }),
            &mut self.fatal,
        )
    }

    /// Function expressions share parameter/body parsing with arrows, but retain
    /// their own receiver and optional recursive-name binding.
    fn parse_function_expression(&mut self) -> Option<ExprId> {
        let kw = self.advance();

        let self_name = if matches!(self.peek().kind, TokenKind::Identifier) {
            let name_tok = self.advance();
            self.reject_eval_or_arguments(name_tok.span);
            Some(self.ident_from_token(&name_tok))
        } else {
            None
        };
        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };

        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec![
                    "a function expression is written `function (a: A, b: B): R { … }`".to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let this_type = if matches!(self.peek().kind, TokenKind::This) {
            self.advance();
            if !matches!(self.peek().kind, TokenKind::Colon) {
                self.error_at_peek_with_help(
                    ts::parameter_implicitly_any("this", "any"),
                    vec!["write its type: `this: T`".to_string()],
                );
                return None;
            }
            self.advance();
            let ty = self.parse_type_annotation()?;
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.advance();
            } else if !matches!(self.peek().kind, TokenKind::RightParen) {
                self.error_at_peek_with_help(
                    ts::token_expected(","),
                    vec![
                        "write `,` or `)` after the `this` parameter: `function (this: T, a: \
                         A): R { … }`"
                            .to_string(),
                    ],
                );
                return None;
            }
            Some(ty)
        } else {
            None
        };
        let params = if matches!(self.peek().kind, TokenKind::RightParen) {
            Vec::new()
        } else {
            let saved_class = self.class_member_body_depth;
            let saved_function = self.function_expression_body_depth;
            self.class_member_body_depth = 0;
            self.function_expression_body_depth = 1;
            let params = self.parse_arrow_param_list();
            self.class_member_body_depth = saved_class;
            self.function_expression_body_depth = saved_function;
            params?
        };
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["parameters are written `(a: A, b: B)`".to_string()],
            );
            return None;
        }
        self.advance();

        let (return_type, type_predicate) = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            self.parse_predicate_or_return_type(TypePos::ArrowReturn)?
        } else {
            (None, None)
        };

        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec![
                    "a function has a body in braces: `function (a: A, b: B): R { … }`".to_string(),
                ],
            );
            return None;
        }
        let saved = self.class_member_body_depth;
        self.class_member_body_depth = 0;
        self.function_expression_body_depth += 1;
        let block = self.parse_block();
        self.function_expression_body_depth -= 1;
        self.class_member_body_depth = saved;
        let block = block?;
        let end = parse_arena_result(self.ast.try_stmt(block), &mut self.fatal)?
            .span
            .end;

        let function = parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Arrow {
                    generics,
                    params,
                    return_type,
                    type_predicate,
                    body: ArrowBody::Block(block),
                },
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )?;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::FunctionExpression {
                    name: self_name,
                    this_type,
                    function,
                },
                span: self.span(kw.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    /// Shorthand methods still use arrow lowering. Reject their receiver syntax
    /// so an enclosing class or function receiver cannot leak into the body.
    fn parse_outer_this_boundary<T>(
        &mut self,
        function_declaration: bool,
        parse: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<T> {
        let saved = self.class_member_body_depth;
        self.class_member_body_depth = 0;
        let saved_function = self.function_expression_body_depth;
        self.function_expression_body_depth = 0;
        let saved_declaration =
            std::mem::replace(&mut self.in_function_declaration, function_declaration);
        let parsed = parse(self);
        self.in_function_declaration = saved_declaration;
        self.class_member_body_depth = saved;
        self.function_expression_body_depth = saved_function;
        parsed
    }

    fn parse_arrow_param_list(&mut self) -> Option<Vec<ParamDecl>> {
        let mut params = Vec::new();
        loop {
            let rest = if matches!(self.peek().kind, TokenKind::DotDotDot) {
                self.advance();
                true
            } else {
                false
            };
            // The lowering pass rewrites expression-body arrows to block form when any param
            // has a destructuring pattern.
            let (name, pattern) = match self.peek().kind {
                TokenKind::LeftBrace | TokenKind::LeftBracket => {
                    if rest {
                        self.error_at_peek("rest parameter cannot be destructured");
                        return None;
                    }
                    let binding = self.parse_binding()?;
                    let placeholder = Ident {
                        name: String::new(),
                        span: binding.span(),
                    };
                    (placeholder, Some(binding))
                }
                _ => {
                    let name_tok = self.expect_binding_identifier(
                        if rest {
                            ts::identifier_expected
                        } else {
                            ts::parameter_declaration_expected
                        },
                        if rest {
                            "name the rest parameter after `...`: `...rest: T[]`"
                        } else {
                            "parameters are written `(a: A, b: B)`"
                        },
                    )?;
                    let name = self.ident_from_token(&name_tok);
                    (name, None)
                }
            };
            let optional = self.parse_parameter_optional(rest, pattern.is_some())?;
            let ty = if matches!(self.peek().kind, TokenKind::Colon) {
                self.advance();
                Some(self.parse_type_annotation()?)
            } else {
                // Rest without annotation is OK at parse time; the typechecker fills it
                // from a contextual function-type hint if available.
                None
            };
            let default = self.parse_parameter_default(rest, optional)?;
            params.push(ParamDecl {
                name,
                ty,
                default,
                optional,
                pattern,
                rest,
                modifiers: None,
            });
            match self.peek().kind {
                TokenKind::Comma => {
                    if rest {
                        let comma = self.advance();
                        self.error_at_with_help(
                            comma.span,
                            ts::rest_parameter_must_be_last(),
                            vec![
                                "move the rest parameter to the end of the list: it takes \
                                 every argument that is left"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    self.advance();
                    if matches!(self.peek().kind, TokenKind::RightParen) {
                        break;
                    }
                }
                TokenKind::RightParen => break,
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected(","),
                        vec![
                            "parameters are written `(a: A, b: B)`: write `,` between two and \
                             `)` after the last"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
        self.check_parameter_order(params.iter().map(ParamOrder::of_param));
        Some(params)
    }

    fn parse_binary(&mut self, min_prec: u8) -> Option<ExprId> {
        self.with_recursion_limit(|parser| parser.parse_binary_inner(min_prec))
    }

    /// Angle tokens stay separate for nested type arguments. Only adjacent
    /// source tokens form a shift; whitespace and comments cannot join them.
    fn peek_shift(&self) -> Option<ShiftToken> {
        let first = self.peek();
        let second = self.peek_at(1);
        if first.span.end != second.span.start {
            return None;
        }
        match (&first.kind, &second.kind) {
            (TokenKind::LessThan, TokenKind::LessThan) => {
                Some(ShiftToken::new(BinOp::Shl, 2, false))
            }
            (TokenKind::LessThan, TokenKind::LessEquals) => {
                Some(ShiftToken::new(BinOp::Shl, 2, true))
            }
            (TokenKind::GreaterThan, TokenKind::GreaterEquals) => {
                Some(ShiftToken::new(BinOp::Shr, 2, true))
            }
            (TokenKind::GreaterThan, TokenKind::GreaterThan) => {
                let third = self.peek_at(2);
                if second.span.end == third.span.start {
                    match third.kind {
                        TokenKind::GreaterThan => {
                            return Some(ShiftToken::new(BinOp::UnsignedShr, 3, false));
                        }
                        TokenKind::GreaterEquals => {
                            return Some(ShiftToken::new(BinOp::UnsignedShr, 3, true));
                        }
                        _ => {}
                    }
                }
                Some(ShiftToken::new(BinOp::Shr, 2, false))
            }
            _ => None,
        }
    }

    fn peek_binary(&self) -> Option<BinaryToken> {
        if let Some(shift) = self.peek_shift() {
            return (!shift.assignment).then_some(BinaryToken {
                op: shift.op,
                precedence: SHIFT_PRECEDENCE,
                tokens: shift.tokens,
            });
        }
        peek_binop(&self.peek().kind).map(|(op, precedence)| BinaryToken {
            op,
            precedence,
            tokens: 1,
        })
    }

    fn parse_binary_inner(&mut self, min_prec: u8) -> Option<ExprId> {
        let mut lhs = self.parse_cast()?;
        // Track the previous op to reject `a || b ?? c` / `a ?? b || c` mixes. Both
        // reach this loop: `??` parses its right operand above `&&` (see
        // `right_operand_min_prec`), so `||` / `&&` after it is left for this check.
        let mut last_op: Option<BinOp> = None;
        let mut reported_mixing = false;
        while let Some(BinaryToken {
            op,
            precedence: prec,
            tokens: count,
        }) = self.peek_binary()
        {
            if prec < min_prec {
                break;
            }
            if !reported_mixing
                && let Some(last) = last_op
                && mixed_logical(last, op)
            {
                reported_mixing = true;
                let op_span = self.peek().span;
                // Parsing continues as if the left side were grouped, so one error
                // inside an `if (...)` header doesn't cascade through the statement.
                // Later mixes in the same chain add nothing, so only the first is reported.
                self.error_at_with_help(
                    op_span,
                    ts::operators_need_parentheses(logical_symbol(last), logical_symbol(op)),
                    vec![mixed_logical_help(last, op)],
                );
            }
            if op == BinOp::Pow
                && let Some(operator) = unary_operator_text(
                    &parse_arena_result(self.ast.try_expr(lhs), &mut self.fatal)?.kind,
                )
            {
                let error_span = parse_arena_result(self.ast.try_expr(lhs), &mut self.fatal)?.span;
                self.error_at_with_help(
                    error_span,
                    ts::unary_before_exponentiation(operator),
                    vec![unary_power_help(operator)],
                );
                return None;
            }
            let loose = matches!(self.peek().kind, TokenKind::EqEq | TokenKind::BangEq);
            for _ in 0..count {
                self.advance();
            }
            let rhs = self.parse_binary(right_operand_min_prec(op, prec))?;
            let lhs_span = parse_arena_result(self.ast.try_expr(lhs), &mut self.fatal)?.span;
            let rhs_span = parse_arena_result(self.ast.try_expr(rhs), &mut self.fatal)?.span;
            if loose {
                self.reject_loose_nullish_comparison(op, lhs, rhs)?;
            }
            lhs = parse_arena_result(
                self.ast.try_push_expr(Expr {
                    kind: ExprKind::Binary { op, lhs, rhs },
                    span: self.span(lhs_span.start, rhs_span.end),
                }),
                &mut self.fatal,
            )?;
            last_op = Some(op);
        }
        Some(lhs)
    }

    // Higher than every binary op, lower than every unary prefix. Left-associative.
    fn parse_cast(&mut self) -> Option<ExprId> {
        let mut expr = self.parse_unary()?;
        while matches!(self.peek().kind, TokenKind::Instanceof)
            || self.peek_identifier_text_is("as")
        {
            let is_instanceof = matches!(self.peek().kind, TokenKind::Instanceof);
            self.advance();
            let ty = self.parse_type_annotation()?;
            let start = parse_arena_result(self.ast.try_expr(expr), &mut self.fatal)?
                .span
                .start;
            let end = ty.span.end;
            let kind = if is_instanceof {
                ExprKind::InstanceOf { value: expr, ty }
            } else {
                self.last_as_type_end = Some(end);
                ExprKind::As { expr, ty }
            };
            expr = parse_arena_result(
                self.ast.try_push_expr(Expr {
                    kind,
                    span: self.span(start, end),
                }),
                &mut self.fatal,
            )?;
        }
        Some(expr)
    }

    fn parse_unary(&mut self) -> Option<ExprId> {
        self.with_recursion_limit(Self::parse_unary_inner)
    }

    fn parse_unary_inner(&mut self) -> Option<ExprId> {
        if self.reject_await_operator() {
            return self.parse_unary();
        }
        // `typeof` is parsed as a unary prefix so `typeof x === "T"` works without a new layer;
        // the typechecker rejects `Typeof` outside the recognized equality fold position.
        if matches!(self.peek().kind, TokenKind::Typeof) {
            return self.parse_prefix_expr(|operand| ExprKind::Typeof { operand });
        }
        if matches!(self.peek().kind, TokenKind::Void) {
            return self.parse_prefix_expr(|operand| ExprKind::Void { operand });
        }
        if self.at_delete_operator() {
            return self.parse_prefix_expr(|operand| ExprKind::Delete { operand });
        }
        if matches!(self.peek().kind, TokenKind::New) {
            let op_tok = self.advance();
            let mut callee = self.parse_atom()?;
            while matches!(self.peek().kind, TokenKind::Dot) {
                self.advance();
                if !matches!(self.peek().kind, TokenKind::Identifier) {
                    self.error_at_peek_with_help(
                        ts::identifier_expected(),
                        vec!["a class of a namespace is named `ns.Name`".to_string()],
                    );
                    return None;
                }
                let ident_tok = self.advance();
                let name = self.ident_from_token(&ident_tok);
                let receiver_span =
                    parse_arena_result(self.ast.try_expr(callee), &mut self.fatal)?.span;
                let combined_span = self.span(receiver_span.start, ident_tok.span.end);
                callee = parse_arena_result(
                    self.ast.try_push_expr(Expr {
                        kind: ExprKind::FieldAccess {
                            receiver: callee,
                            name,
                        },
                        span: combined_span,
                    }),
                    &mut self.fatal,
                )?;
            }
            let type_args = if matches!(self.peek().kind, TokenKind::LessThan) {
                let saved_pos = self.pos;
                let saved_splits = self.split_type_tokens.len();
                let saved_diag_len = self.diagnostics.len();
                if let Some(args) = self.try_parse_type_args_only() {
                    Some(args)
                } else {
                    self.restore_type_tokens(saved_splits);
                    self.pos = saved_pos;
                    self.diagnostics.truncate(saved_diag_len);
                    None
                }
            } else {
                None
            };
            if !matches!(self.peek().kind, TokenKind::LeftParen) {
                self.error_at_peek("expected `(` after constructor name in `new` expression");
                return None;
            }
            self.advance();
            let args = if matches!(self.peek().kind, TokenKind::RightParen) {
                Vec::new()
            } else {
                self.parse_call_args()?
            };
            if !matches!(self.peek().kind, TokenKind::RightParen) {
                self.error_at_peek_with_help(
                    ts::token_expected(")"),
                    vec![
                        "arguments are written `new Name(a, b)`, with `,` between two".to_string(),
                    ],
                );
                return None;
            }
            let close = self.advance();
            let new_expr = parse_arena_result(
                self.ast.try_push_expr(Expr {
                    kind: ExprKind::New {
                        callee,
                        type_args,
                        args,
                    },
                    span: self.span(op_tok.span.start, close.span.end),
                }),
                &mut self.fatal,
            )?;
            // `new Foo()` is a postfix primary: `new Map().set(...)`, `new Map().size`,
            // `new Foo()[i]` all continue the chain off the constructor result.
            return self.parse_postfix_from(new_expr);
        }
        let op = match self.peek().kind {
            TokenKind::Bang => UnOp::Not,
            TokenKind::Tilde => UnOp::BitNot,
            TokenKind::Minus => UnOp::Neg,
            TokenKind::Plus => UnOp::Pos,
            _ => return self.parse_postfix(),
        };
        self.parse_prefix_expr(|operand| ExprKind::Unary { op, operand })
    }

    /// Consume a prefix operator and its operand, spanning both.
    fn parse_prefix_expr(&mut self, kind: impl FnOnce(ExprId) -> ExprKind) -> Option<ExprId> {
        let op_tok = self.advance();
        // ASI cannot distinguish the `void` type from the expression operator.
        // In expression position a newline after the keyword still awaits an operand.
        if matches!(op_tok.kind, TokenKind::Void) && self.at_inserted_semicolon() {
            self.advance();
        }
        let operand = self.parse_unary()?;
        let operand_span = parse_arena_result(self.ast.try_expr(operand), &mut self.fatal)?.span;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: kind(operand),
                span: self.span(op_tok.span.start, operand_span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_postfix(&mut self) -> Option<ExprId> {
        let expr = self.parse_atom()?;
        self.parse_postfix_from(expr)
    }

    fn parse_postfix_from(&mut self, mut expr: ExprId) -> Option<ExprId> {
        // OptionalChain is emitted once at end-of-loop so a speculative-`<` rewind
        // never strands a half-built chain. Everything before the first `?.` accumulates
        // in `expr` normally; from the first `?.` onward ops go into `parts`.
        let mut chain_parts: Option<(ExprId, Vec<crate::ChainPart>)> = None;
        loop {
            match self.peek().kind {
                TokenKind::LeftParen => {
                    if let Some((_, parts)) = &mut chain_parts {
                        let part = self.parse_chain_call_tail(/*optional=*/ false)?;
                        parts.push(part);
                    } else {
                        expr = self.parse_call_tail(expr, None)?;
                    }
                }
                TokenKind::Dot => {
                    if let Some((_, parts)) = &mut chain_parts {
                        let part = self.parse_chain_field_tail(/*optional=*/ false)?;
                        parts.push(part);
                    } else {
                        expr = self.parse_field_access_tail(expr)?;
                    }
                }
                TokenKind::LeftBracket => {
                    if let Some((_, parts)) = &mut chain_parts {
                        let part = self.parse_chain_index_tail(/*optional=*/ false)?;
                        parts.push(part);
                    } else {
                        expr = self.parse_index_access_tail(expr)?;
                    }
                }
                TokenKind::QuestionDot => {
                    if chain_parts.is_none() {
                        chain_parts = Some((expr, Vec::new()));
                    }
                    self.advance();
                    let part = match self.peek().kind {
                        TokenKind::LeftParen => self.parse_chain_call_tail(true)?,
                        TokenKind::LeftBracket => self.parse_chain_index_tail(true)?,
                        _ if is_property_name(&self.peek().kind) => {
                            self.parse_chain_field_tail(true)?
                        }
                        _ => {
                            let forms = "after `?.`, write a field name, `(` for a call, or `[` for an \
                                         index: `object?.name`, `f?.(a)`, `items?.[0]`";
                            self.error_at_peek_with_help(
                                ts::identifier_expected(),
                                vec![forms.to_string()],
                            );
                            return None;
                        }
                    };
                    if let Some((_, parts)) = &mut chain_parts {
                        parts.push(part);
                    }
                }
                // `<` after a callable expression might be a generic call `f<T>(args)`.
                // Speculatively parse; on failure restore state and let `parse_binary`
                // treat `<` as a comparison.
                TokenKind::LessThan => {
                    let saved_pos = self.pos;
                    let saved_splits = self.split_type_tokens.len();
                    let saved_diag_len = self.diagnostics.len();
                    if let Some((_, parts)) = &mut chain_parts {
                        if let Some(type_args) = self.try_parse_type_args_only()
                            && matches!(self.peek().kind, TokenKind::LeftParen)
                        {
                            let mut part = self.parse_chain_call_tail(false)?;
                            if let crate::ChainPart::Call {
                                type_args: arguments,
                                ..
                            } = &mut part
                            {
                                *arguments = Some(type_args);
                            }
                            parts.push(part);
                            continue;
                        }
                        self.restore_type_tokens(saved_splits);
                        self.pos = saved_pos;
                        self.diagnostics.truncate(saved_diag_len);
                        break;
                    }
                    if let Some(call_id) = self.try_parse_generic_call_tail(expr) {
                        expr = call_id;
                    } else {
                        self.restore_type_tokens(saved_splits);
                        self.pos = saved_pos;
                        self.diagnostics.truncate(saved_diag_len);
                        break;
                    }
                }
                TokenKind::Bang => {
                    if let Some((_, parts)) = &mut chain_parts {
                        let tok = self.advance();
                        parts.push(crate::ChainPart::NonNull { span: tok.span });
                        continue;
                    }
                    let tok = self.advance();
                    let start = parse_arena_result(self.ast.try_expr(expr), &mut self.fatal)?
                        .span
                        .start;
                    expr = parse_arena_result(
                        self.ast.try_push_expr(Expr {
                            kind: ExprKind::PostfixUnary {
                                op: PostfixOp::NonNullAssert,
                                operand: expr,
                            },
                            span: self.span(start, tok.span.end),
                        }),
                        &mut self.fatal,
                    )?;
                }
                // Postfix `++`/`--` terminates the chain; `a?.b++` is rejected.
                TokenKind::PlusPlus | TokenKind::MinusMinus => {
                    if chain_parts.is_some() {
                        break;
                    }
                    let tok = self.advance();
                    let op = if matches!(tok.kind, TokenKind::PlusPlus) {
                        PostfixOp::Inc
                    } else {
                        PostfixOp::Dec
                    };
                    let start = parse_arena_result(self.ast.try_expr(expr), &mut self.fatal)?
                        .span
                        .start;
                    expr = parse_arena_result(
                        self.ast.try_push_expr(Expr {
                            kind: ExprKind::PostfixUnary { op, operand: expr },
                            span: self.span(start, tok.span.end),
                        }),
                        &mut self.fatal,
                    )?;
                    break;
                }
                _ => break,
            }
        }
        if let Some((base, parts)) = chain_parts {
            let base_span = parse_arena_result(self.ast.try_expr(base), &mut self.fatal)?.span;
            let end = parts.last().map_or(base_span.end, |p| p.span().end);
            Some(parse_arena_result(
                self.ast.try_push_expr(Expr {
                    kind: ExprKind::OptionalChain { base, parts },
                    span: self.span(base_span.start, end),
                }),
                &mut self.fatal,
            )?)
        } else {
            Some(expr)
        }
    }

    // `.` is consumed here for the non-optional case; `?.` was consumed by the caller.
    fn parse_chain_field_tail(&mut self, optional: bool) -> Option<crate::ChainPart> {
        let start_pos = self.peek().span.start;
        if !optional {
            self.advance();
        }
        let name_tok = if is_property_name(&self.peek().kind) {
            self.advance()
        } else {
            let what = if optional { "?." } else { "." };
            self.error_at_peek_with_help(
                ts::identifier_expected(),
                vec![format!("write a field name after `{what}`")],
            );
            return None;
        };
        let name = self.ident_from_token(&name_tok);
        let end = name.span.end;
        Some(crate::ChainPart::Field {
            name,
            optional,
            span: self.span(start_pos, end),
        })
    }

    fn parse_chain_index_tail(&mut self, optional: bool) -> Option<crate::ChainPart> {
        let open = self.advance();
        let idx = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek_with_help(
                ts::token_expected("]"),
                vec!["an element is read as `items?.[index]`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        Some(crate::ChainPart::Index {
            idx,
            optional,
            span: self.span(open.span.start, close.span.end),
        })
    }

    fn parse_chain_call_tail(&mut self, optional: bool) -> Option<crate::ChainPart> {
        let open = self.advance();
        let args = if matches!(self.peek().kind, TokenKind::RightParen) {
            Vec::new()
        } else {
            self.parse_call_args()?
        };
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["arguments are written `name?.(a, b)`, with `,` between two".to_string()],
            );
            return None;
        }
        let close = self.advance();
        Some(crate::ChainPart::Call {
            args,
            type_args: None,
            optional,
            span: self.span(open.span.start, close.span.end),
        })
    }

    fn parse_field_access_tail(&mut self, receiver: ExprId) -> Option<ExprId> {
        self.advance();
        // Keywords are valid field names, as `ok.default` and `x.new` are.
        let name_tok = if is_property_name(&self.peek().kind) {
            self.advance()
        } else {
            self.error_at_peek_with_help(
                ts::identifier_expected(),
                vec![
                    "write a field name after `.`: `object.name`, or `object[key]` for a \
                     computed one"
                        .to_string(),
                ],
            );
            return None;
        };
        let name = self.ident_from_token(&name_tok);
        let receiver_span = parse_arena_result(self.ast.try_expr(receiver), &mut self.fatal)?.span;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::FieldAccess {
                    receiver,
                    name: name.clone(),
                },
                span: self.span(receiver_span.start, name.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_index_access_tail(&mut self, receiver: ExprId) -> Option<ExprId> {
        self.advance();
        let index = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek_with_help(
                ts::token_expected("]"),
                vec!["an element is read as `items[index]`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        let receiver_span = parse_arena_result(self.ast.try_expr(receiver), &mut self.fatal)?.span;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::IndexAccess { receiver, index },
                span: self.span(receiver_span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_call_tail(
        &mut self,
        callee: ExprId,
        type_args: Option<Vec<TypeAnnotation>>,
    ) -> Option<ExprId> {
        self.advance();
        let args = if matches!(self.peek().kind, TokenKind::RightParen) {
            Vec::new()
        } else {
            self.parse_call_args()?
        };
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["arguments are written `name(a, b)`, with `,` between two".to_string()],
            );
            return None;
        }
        let close = self.advance();

        let callee_span = parse_arena_result(self.ast.try_expr(callee), &mut self.fatal)?.span;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Call {
                    callee,
                    type_args,
                    args,
                },
                span: self.span(callee_span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    // Caller restores position + diagnostics on `None` so `<` is re-interpreted as comparison.
    fn try_parse_generic_call_tail(&mut self, callee: ExprId) -> Option<ExprId> {
        let type_args = self.try_parse_type_args_only()?;
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            return None;
        }
        self.parse_call_tail(callee, Some(type_args))
    }

    fn try_parse_type_args_only(&mut self) -> Option<Vec<TypeAnnotation>> {
        if !matches!(self.peek().kind, TokenKind::LessThan) {
            return self.invariant_failure("type argument parser expected `<`");
        }
        self.advance();

        if matches!(
            self.peek().kind,
            TokenKind::GreaterThan | TokenKind::GreaterEquals
        ) {
            return None;
        }

        let mut type_args = Vec::new();
        loop {
            let ta = self.parse_type_annotation()?;
            type_args.push(ta);
            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                    if matches!(
                        self.peek().kind,
                        TokenKind::GreaterThan | TokenKind::GreaterEquals
                    ) {
                        self.consume_type_close()?;
                        break;
                    }
                }
                TokenKind::GreaterThan | TokenKind::GreaterEquals => {
                    self.consume_type_close()?;
                    break;
                }
                _ => return None,
            }
        }
        Some(type_args)
    }

    fn parse_call_args(&mut self) -> Option<Vec<ExprId>> {
        let mut args = Vec::new();
        loop {
            let spread = matches!(self.peek().kind, TokenKind::DotDotDot);
            if spread {
                self.advance();
            }
            let arg = self.parse_expression()?;
            if spread {
                self.ast.call_spread_args.insert(arg);
            }
            args.push(arg);
            match self.peek().kind {
                TokenKind::Comma => {
                    self.advance();
                    if matches!(self.peek().kind, TokenKind::RightParen) {
                        return Some(args);
                    }
                }
                TokenKind::RightParen => return Some(args),
                _ => {
                    // A `;` or the end of the source can only follow the whole call.
                    let missing =
                        if matches!(self.peek().kind, TokenKind::Semicolon | TokenKind::Eof) {
                            ")"
                        } else {
                            ","
                        };
                    self.error_at_peek_with_help(
                        ts::token_expected(missing),
                        vec![
                            "arguments are written `name(a, b)`: write `,` between two and `)` \
                             after the last"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
    }

    /// `<T>expr`, TypeScript's original cast syntax, lowered to the same
    /// [`ExprKind::As`] node `expr as T` produces — so it is checked and emitted
    /// identically, including the runtime `ref.test` our `as` performs.
    ///
    /// The operand is a unary expression, which is what binds `<T>-1` as a cast of
    /// `-1` rather than a cast of `1` that is then negated.
    fn parse_angle_cast(&mut self) -> Option<ExprId> {
        let open = self.advance();
        let ty = self.parse_type_annotation()?;
        if !matches!(self.peek().kind, TokenKind::GreaterThan) {
            self.error_at_peek_with_help(
                ts::token_expected(">"),
                vec!["a type assertion is written `<T>value`, or `value as T`".to_string()],
            );
            return None;
        }
        self.advance();
        let expr = self.parse_unary()?;
        let end = parse_arena_result(self.ast.try_expr(expr), &mut self.fatal)?
            .span
            .end;
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::As { expr, ty },
                span: self.span(open.span.start, end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_atom(&mut self) -> Option<ExprId> {
        match self.peek().kind {
            // `<T>expr` — the older spelling of `expr as T`, lowered to the same node.
            // Unambiguous only because this is an atom's first token: a `<` that means
            // comparison always has a left operand, and one that opens a generic
            // argument list always follows a callee, so neither reaches here.
            TokenKind::LessThan => return self.parse_angle_cast(),
            TokenKind::LeftParen => return self.parse_paren(),
            // `{` here is an object literal; statement-start `{` is dispatched to
            // `parse_block` before `parse_atom` runs, so the two stay disjoint.
            TokenKind::LeftBrace => return self.parse_object_literal(),
            TokenKind::LeftBracket => return self.parse_array_literal(),
            TokenKind::TemplateHead(_) => return self.parse_template_literal(),
            TokenKind::This => return self.parse_this_or_super(true),
            TokenKind::Super => return self.parse_this_or_super(false),
            TokenKind::Function => return self.parse_function_expression(),
            _ => {}
        }
        if !matches!(
            self.peek().kind,
            TokenKind::NumberLiteral(_)
                | TokenKind::BigIntLiteral(_)
                | TokenKind::StringLiteral(_)
                | TokenKind::TemplateNoSubstitution(_)
                | TokenKind::BooleanLiteral(_)
                | TokenKind::NullLiteral
                | TokenKind::Identifier
                | TokenKind::RegexLiteral { .. }
        ) {
            self.error_at_peek_with_help(
                ts::expression_expected(),
                vec!["a value belongs here: a literal, a name, a call or an operation".to_string()],
            );
            return None;
        }
        let tok = self.advance();
        let span = tok.span;
        let kind = match tok.kind {
            TokenKind::NumberLiteral(v) => ExprKind::Number(v),
            TokenKind::BigIntLiteral(s) => ExprKind::BigInt(s),
            TokenKind::StringLiteral(s) => ExprKind::String(s),
            TokenKind::TemplateNoSubstitution(s) => ExprKind::String(s),
            TokenKind::BooleanLiteral(b) => ExprKind::Boolean(b),
            TokenKind::NullLiteral => ExprKind::Null,
            TokenKind::Identifier => ExprKind::Identifier(Ident {
                name: self.source[span.start as usize..span.end as usize].to_string(),
                span,
            }),
            TokenKind::RegexLiteral { source, flags } => ExprKind::Regex { source, flags },
            // No cursor movement occurs between the accepted-kind check and advance.
            _ => unreachable!("advance preserves the accepted expression token"),
        };
        parse_arena_result(self.ast.try_push_expr(Expr { kind, span }), &mut self.fatal)
    }

    /// Ordinary functions establish a `this` boundary and exclude an enclosing
    /// class's `super`; arrows inherit the current parsing context.
    fn parse_this_or_super(&mut self, is_this: bool) -> Option<ExprId> {
        let tok = self.advance();
        let span = tok.span;
        if !is_this && self.class_member_body_depth == 0 {
            self.error_at_with_help(
                span,
                ts::super_outside_derived_member(),
                vec![
                    "call `super(...)` in a subclass constructor or `super.method(...)` \
                     in a subclass method"
                        .to_string(),
                ],
            );
        }
        let kind = if is_this
            && self.class_member_body_depth == 0
            && self.function_expression_body_depth == 0
        {
            ExprKind::ThisOutsideReceiver {
                in_function_declaration: self.in_function_declaration,
            }
        } else if is_this {
            ExprKind::This
        } else {
            ExprKind::Super {
                names_member: matches!(self.peek().kind, TokenKind::Dot | TokenKind::LeftBracket),
            }
        };
        parse_arena_result(self.ast.try_push_expr(Expr { kind, span }), &mut self.fatal)
    }

    // parse_atom dispatches immediately after matching TemplateHead.
    // The remaining template tokens are still parsed and diagnosed normally.
    fn parse_template_literal(&mut self) -> Option<ExprId> {
        let head_tok = self.advance();
        let TokenKind::TemplateHead(head) = head_tok.kind else {
            unreachable!("template dispatch requires TemplateHead");
        };
        let start = head_tok.span.start;
        let mut parts: Vec<String> = vec![head];
        let mut exprs: Vec<ExprId> = Vec::new();
        let mut substitution_spans: Vec<Span> = Vec::new();
        // The token before a substitution ends just past its `${`; the one after
        // starts at its `}`.
        let mut substitution_start = head_tok.span.end.saturating_sub(2);
        loop {
            let expr = self.parse_expression()?;
            exprs.push(expr);
            let closing = self.peek().span.start;
            let substitution_span = self.span(substitution_start, closing.saturating_add(1));
            match self.peek().kind.clone() {
                TokenKind::TemplateMiddle(s) => {
                    let tok = self.advance();
                    substitution_spans.push(substitution_span);
                    substitution_start = tok.span.end.saturating_sub(2);
                    parts.push(s);
                }
                TokenKind::TemplateTail(s) => {
                    let tok = self.advance();
                    substitution_spans.push(substitution_span);
                    parts.push(s);
                    return parse_arena_result(
                        self.ast.try_push_expr(Expr {
                            kind: ExprKind::TemplateLiteral {
                                parts,
                                exprs,
                                substitution_spans,
                            },
                            span: self.span(start, tok.span.end),
                        }),
                        &mut self.fatal,
                    );
                }
                _ => {
                    self.error_at_peek_with_help(
                        ts::token_expected("}"),
                        vec![
                            "a value in a template is written `` `text ${value} text` ``: \
                             close each `${` with `}`"
                                .to_string(),
                        ],
                    );
                    return None;
                }
            }
        }
    }

    fn parse_object_literal(&mut self) -> Option<ExprId> {
        let open = self.advance();

        let mut members: Vec<ObjectLiteralMember> = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            loop {
                if matches!(self.peek().kind, TokenKind::DotDotDot) {
                    let dots = self.advance();
                    let value = self.parse_expression()?;
                    let value_span =
                        parse_arena_result(self.ast.try_expr(value), &mut self.fatal)?.span;
                    members.push(ObjectLiteralMember::Spread {
                        value,
                        span: self.span(dots.span.start, value_span.end),
                    });
                } else if matches!(self.peek().kind, TokenKind::LeftBracket) {
                    self.advance();
                    let key = self.parse_expression()?;
                    if !matches!(self.peek().kind, TokenKind::RightBracket) {
                        self.error_at_peek_with_help(
                            ts::token_expected("]"),
                            vec!["a computed field is written `{ [key]: value }`".to_string()],
                        );
                        return None;
                    }
                    self.advance();
                    if !matches!(self.peek().kind, TokenKind::Colon) {
                        self.error_at_peek_with_help(
                            ts::token_expected(":"),
                            vec![
                                "a computed field is written `{ [key]: value }`; computed \
                                 methods are not supported"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                    self.advance();
                    let value = self.parse_expression()?;
                    members.push(ObjectLiteralMember::Computed { key, value });
                } else {
                    let field = self.parse_object_literal_field()?;
                    // Spread members are dynamic — only literal fields participate in
                    // the duplicate-key check.
                    if let Some(existing) = members.iter().find_map(|m| match m {
                        ObjectLiteralMember::Field(f) if f.name.name == field.name.name => Some(f),
                        _ => None,
                    }) {
                        self.diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            span: field.name.span,
                            message: ts::duplicate_object_literal_property(),
                            help: vec![format!(
                                "remove one of the two `{}` fields",
                                field.name.name
                            )],
                            notes: vec![(existing.name.span, "first defined here".into())],
                        });
                        // Keep parsing so the user sees all duplicates at once.
                    }
                    members.push(ObjectLiteralMember::Field(field));
                }
                if self.at_inserted_semicolon()
                    && matches!(self.peek_at(1).kind, TokenKind::RightBrace)
                {
                    self.advance();
                }
                match self.peek().kind {
                    TokenKind::Comma => {
                        self.advance();
                        if matches!(self.peek().kind, TokenKind::RightBrace) {
                            break;
                        }
                    }
                    TokenKind::RightBrace => break,
                    _ => {
                        self.error_at_peek_with_help(
                            ts::token_expected(","),
                            vec![
                                "an object is written `{ name: value, other: value }`: write \
                                 `,` between two fields and `}` after the last"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                }
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("}"),
                vec!["an object literal ends with `}`".to_string()],
            );
            return None;
        }
        let close = self.advance();

        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::ObjectLiteral { members },
                span: self.span(open.span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_object_literal_field(&mut self) -> Option<ObjectLiteralField> {
        self.reject_async_member_modifier();
        let (name, shorthandable) = match self.peek().kind.clone() {
            TokenKind::Identifier => {
                let tok = self.advance();
                (self.ident_from_token(&tok), true)
            }
            kind if is_property_name(&kind) => {
                let tok = self.advance();
                (self.ident_from_token(&tok), false)
            }
            TokenKind::StringLiteral(_) | TokenKind::NumberLiteral(_) => {
                let tok = self.advance();
                (self.property_ident_from_token(&tok), false)
            }
            _ => {
                self.error_at_peek_with_help(
                    ts::property_assignment_expected(),
                    vec![
                        "write a field of the object here: `name: value`, `name` or `...other`"
                            .to_string(),
                    ],
                );
                return None;
            }
        };

        // `{ m(x: T): R { … } }` is shorthand for `{ m: (x: T): R => { … } }`. Method
        // shorthand carries no `this` of its own here, for the same reason a function
        // expression does not, so the arrow is an exact lowering. Checked before the
        // `:` branch and independently of `shorthandable`, because a keyword or string
        // key can name a method too.
        if matches!(self.peek().kind, TokenKind::LeftParen | TokenKind::LessThan) {
            let value = self.parse_method_shorthand_body(name.span)?;
            return Some(ObjectLiteralField { name, value });
        }

        if !matches!(self.peek().kind, TokenKind::Colon) {
            // `{ x }` is shorthand for `{ x: x }`. Only identifier keys can use
            // it — a string key like `{ "x" }` has no binding to reference.
            if shorthandable {
                let value = parse_arena_result(
                    self.ast.try_push_expr(Expr {
                        kind: ExprKind::Identifier(name.clone()),
                        span: name.span,
                    }),
                    &mut self.fatal,
                )?;
                return Some(ObjectLiteralField { name, value });
            }
            self.error_at_peek_with_help(
                ts::token_expected(":"),
                vec![
                    "an object is written `{ name: value, other: value }`, with `:` before \
                     each value"
                        .to_string(),
                ],
            );
            return None;
        }
        self.advance();

        let value = self.parse_expression()?;
        Some(ObjectLiteralField { name, value })
    }

    /// The `(params): R { … }` tail of an object-literal method, lowered to an arrow.
    /// `name_span` is the key's span, so the arrow spans the whole member.
    fn parse_method_shorthand_body(&mut self, name_span: Span) -> Option<ExprId> {
        let generics = if matches!(self.peek().kind, TokenKind::LessThan) {
            self.parse_generic_param_list()?
        } else {
            Vec::new()
        };
        if !matches!(self.peek().kind, TokenKind::LeftParen) {
            self.error_at_peek_with_help(
                ts::token_expected("("),
                vec!["a method is written `name<T>(a: A): R { … }`".to_string()],
            );
            return None;
        }
        self.advance();

        let params = if matches!(self.peek().kind, TokenKind::RightParen) {
            Vec::new()
        } else {
            self.parse_arrow_param_list()?
        };
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["parameters are written `(a: A, b: B)`".to_string()],
            );
            return None;
        }
        self.advance();

        let (return_type, type_predicate) = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            self.parse_predicate_or_return_type(TypePos::ArrowReturn)?
        } else {
            (None, None)
        };

        if !matches!(self.peek().kind, TokenKind::LeftBrace) {
            self.error_at_peek_with_help(
                ts::token_expected("{"),
                vec!["a method is written `name(a: A): R { … }`".to_string()],
            );
            return None;
        }
        let block = self.parse_outer_this_boundary(false, Self::parse_block)?;
        let end = parse_arena_result(self.ast.try_stmt(block), &mut self.fatal)?
            .span
            .end;

        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Arrow {
                    generics,
                    params,
                    return_type,
                    type_predicate,
                    body: ArrowBody::Block(block),
                },
                span: self.span(name_span.start, end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_array_literal(&mut self) -> Option<ExprId> {
        let open = self.advance();

        let mut elements: Vec<ArrayLiteralElement> = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            loop {
                let element = if matches!(self.peek().kind, TokenKind::DotDotDot) {
                    let dots = self.advance();
                    let value = self.parse_expression()?;
                    let value_span =
                        parse_arena_result(self.ast.try_expr(value), &mut self.fatal)?.span;
                    ArrayLiteralElement::Spread {
                        value,
                        span: self.span(dots.span.start, value_span.end),
                    }
                } else {
                    ArrayLiteralElement::Value(self.parse_expression()?)
                };
                elements.push(element);
                match self.peek().kind {
                    TokenKind::Comma => {
                        self.advance();
                        if matches!(self.peek().kind, TokenKind::RightBracket) {
                            break;
                        }
                    }
                    TokenKind::RightBracket => break,
                    _ => {
                        self.error_at_peek_with_help(
                            ts::token_expected(","),
                            vec![
                                "an array is written `[a, b]`: write `,` between two elements \
                                 and `]` after the last"
                                    .to_string(),
                            ],
                        );
                        return None;
                    }
                }
            }
        }

        if !matches!(self.peek().kind, TokenKind::RightBracket) {
            self.error_at_peek_with_help(
                ts::token_expected("]"),
                vec!["an array ends with `]`: `[a, b]`".to_string()],
            );
            return None;
        }
        let close = self.advance();

        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::ArrayLiteral { elements },
                span: self.span(open.span.start, close.span.end),
            }),
            &mut self.fatal,
        )
    }

    fn parse_paren(&mut self) -> Option<ExprId> {
        let open = self.advance();
        let inner = self.parse_expression()?;
        if !matches!(self.peek().kind, TokenKind::RightParen) {
            self.error_at_peek_with_help(
                ts::token_expected(")"),
                vec!["each `(` is closed by a `)`".to_string()],
            );
            return None;
        }
        let close = self.advance();
        let span = self.span(open.span.start, close.span.end);
        parse_arena_result(
            self.ast.try_push_expr(Expr {
                kind: ExprKind::Paren(inner),
                span,
            }),
            &mut self.fatal,
        )
    }

    fn with_recursion_limit<T>(&mut self, parse: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.fatal.is_some() {
            return None;
        }
        if self.recursion_limit_span.is_some() || self.recursion_depth >= MAX_PARSE_DEPTH {
            self.stop_at_recursion_limit();
            return None;
        }
        self.recursion_depth += 1;
        let result = parse(self);
        self.recursion_depth -= 1;
        result
    }

    fn stop_at_recursion_limit(&mut self) {
        self.recursion_limit_span.get_or_insert(self.peek().span);
        // Stop recovery and enclosing block loops as well as recursive calls.
        self.pos = self.tokens.len().saturating_sub(1);
    }

    fn recover(&mut self) {
        while !self.is_at_eof() {
            match self.peek().kind {
                TokenKind::Semicolon => {
                    self.advance();
                    return;
                }
                TokenKind::RightBrace
                | TokenKind::Let
                | TokenKind::Const
                | TokenKind::Function
                | TokenKind::Export
                | TokenKind::If
                | TokenKind::While
                | TokenKind::Return
                | TokenKind::Try
                | TokenKind::Throw => return,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&self.eof)
    }

    fn peek_at(&self, offset: usize) -> &Token {
        self.pos
            .checked_add(offset)
            .and_then(|index| self.tokens.get(index))
            .unwrap_or(&self.eof)
    }

    /// ASI inserts its `;` as a zero-width token; a written `;` always has width.
    fn at_inserted_semicolon(&self) -> bool {
        let token = self.peek();
        matches!(token.kind, TokenKind::Semicolon) && token.span.start == token.span.end
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos < self.tokens.len().saturating_sub(1) {
            self.pos += 1;
        }
        tok
    }

    fn is_at_eof(&self) -> bool {
        self.fatal.is_some() || matches!(self.peek().kind, TokenKind::Eof)
    }

    /// Whether a line break separates the next token from the one before it.
    fn line_break_before_peek(&self) -> bool {
        self.source_has_line_break(self.prev_token_end(), self.peek().span.start)
    }

    /// Whether a line break separates the next token from the one after it.
    fn line_break_after_peek(&self) -> bool {
        self.source_has_line_break(self.peek().span.end, self.peek_at(1).span.start)
    }

    /// The ASI pass drops newline tokens, so line breaks between tokens are read
    /// from the source.
    fn source_has_line_break(&self, start: u32, end: u32) -> bool {
        self.source
            .get(start as usize..end as usize)
            .is_some_and(|gap| gap.contains(['\n', '\r']))
    }

    /// Whether the statement being parsed ends here: at a `;`, or at a line break
    /// right after an `as T`. ASI keeps a `[` or `(` on the next line attached, but
    /// the type already stopped at the break (see `parse_type_array_inner`), and no
    /// expression continues past a type, so TypeScript ends the statement there.
    fn at_statement_end(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Semicolon)
            || (self.last_as_type_end == Some(self.prev_token_end())
                && self.line_break_before_peek())
    }

    /// Consumes the `;` that [`Parser::at_statement_end`] found, if there is one, and
    /// returns the statement's end offset.
    fn finish_statement(&mut self) -> u32 {
        if matches!(self.peek().kind, TokenKind::Semicolon) {
            return self.advance().span.end;
        }
        self.prev_token_end()
    }

    /// End offset of the most recently consumed token (the body of the file's first
    /// token if nothing has been consumed yet).
    fn prev_token_end(&self) -> u32 {
        self.tokens
            .get(self.pos.saturating_sub(1))
            .unwrap_or(&self.eof)
            .span
            .end
    }

    fn take_leading_doc(&mut self) -> Option<crate::DocComment> {
        let parsed = self
            .peek()
            .leading_doc
            .as_ref()
            .map(crate::parse_doc_comment)
            .transpose();
        match parsed {
            Ok(doc) => doc,
            Err(error) => {
                self.fatal = Some(error.into_compiler_failure(CompilerStage::Parse));
                None
            }
        }
    }

    fn parse_doc(&mut self, raw: &crate::RawDoc) -> Option<crate::DocComment> {
        match crate::parse_doc_comment(raw) {
            Ok(doc) => Some(doc),
            Err(error) => {
                self.fatal = Some(error.into_compiler_failure(CompilerStage::Parse));
                None
            }
        }
    }

    /// JavaScript forbids a `"use strict"` directive in a function whose parameters
    /// aren't all plain names: one with a default, a pattern, or `...`. As TypeScript
    /// does, each such parameter and the directive are reported.
    fn reject_use_strict_with_non_simple_params(&mut self) {
        let mut functions: Vec<(Vec<Span>, StmtId)> = Vec::new();
        let non_simple = |param: &ParamDecl| {
            (param.default.is_some() || param.pattern.is_some() || param.rest).then(|| {
                param
                    .pattern
                    .as_ref()
                    .map_or(param.name.span, Binding::span)
            })
        };
        for expr in self.ast.source_expressions() {
            if let ExprKind::Arrow {
                params,
                body: ArrowBody::Block(body),
                ..
            } = &expr.kind
            {
                functions.push((params.iter().filter_map(non_simple).collect(), *body));
            }
        }
        for stmt in self.ast.source_statements() {
            match &stmt.kind {
                StmtKind::Function { params, body, .. } => {
                    functions.push((params.iter().filter_map(non_simple).collect(), *body));
                }
                StmtKind::ClassDecl { members, .. } => {
                    for member in members {
                        match member {
                            ClassMember::Method { params, body, .. }
                            | ClassMember::Constructor { params, body, .. } => {
                                functions
                                    .push((params.iter().filter_map(non_simple).collect(), *body));
                            }
                            ClassMember::Accessor { param, body, .. } => {
                                let params = param.as_deref().and_then(non_simple);
                                functions.push((params.into_iter().collect(), *body));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        for (params, body) in functions {
            if params.is_empty() {
                continue;
            }
            let Some(directive) = self.use_strict_directive(body) else {
                continue;
            };
            for span in params {
                self.error_at_with_help(
                    span,
                    ts::parameter_not_allowed_with_use_strict(),
                    vec![
                        "remove the `\"use strict\"` directive: Submilli code is always strict"
                            .to_string(),
                    ],
                );
            }
            self.error_at_with_help(
                directive,
                ts::use_strict_with_non_simple_parameters(),
                vec!["remove the directive; Submilli code is always strict".into()],
            );
        }
    }

    /// The span of a `"use strict"` directive in the prologue of a function body:
    /// the string-literal statements it starts with. As in TypeScript, the string's
    /// value decides, so an escape spelling it counts too; a template doesn't.
    fn use_strict_directive(&self, body: StmtId) -> Option<Span> {
        let StmtKind::Block(stmts) = &self.ast.try_stmt(body).ok()?.kind else {
            return None;
        };
        for stmt in stmts {
            let stmt = self.ast.try_stmt(*stmt).ok()?;
            let StmtKind::Expr(expr) = stmt.kind else {
                return None;
            };
            let expr = self.ast.try_expr(expr).ok()?;
            let ExprKind::String(value) = &expr.kind else {
                return None;
            };
            if self.source.as_bytes().get(expr.span.start as usize) == Some(&b'`') {
                return None;
            }
            if value == "use strict" {
                return Some(stmt.span);
            }
        }
        None
    }

    fn error_at(&mut self, span: Span, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            span,
            message: message.into(),
            help: vec![],
            notes: vec![],
        });
    }

    /// `==` is `===` here, so `x == null` would silently miss `undefined` — the
    /// one case where TypeScript's loose equality differs in a way code relies on.
    fn reject_loose_nullish_comparison(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
    ) -> Option<()> {
        let lhs_span = parse_arena_result(self.ast.try_expr(lhs), &mut self.fatal)?.span;
        let rhs_span = parse_arena_result(self.ast.try_expr(rhs), &mut self.fatal)?.span;
        let (nullish, operand, nullish_first) =
            match (self.nullish_operand(lhs)?, self.nullish_operand(rhs)?) {
                (Some(left), Some(right)) => {
                    self.reject_nullish_against_nullish(op, lhs_span, rhs_span, [left, right]);
                    return Some(());
                }
                (None, Some(nullish)) => (nullish, lhs, false),
                (Some(nullish), None) => (nullish, rhs, true),
                (None, None) => return Some(()),
            };
        let comparison = LooseComparison {
            nullish,
            nullish_first,
            negated: op == BinOp::NotEq,
        };
        let operand_span = parse_arena_result(self.ast.try_expr(operand), &mut self.fatal)?.span;
        let x = self.single_line_source(operand_span).unwrap_or("x");
        let strict = self.strict_suggestion(&comparison, x);
        let either = self.either_suggestion(&comparison, operand, x)?;
        let literal = comparison.nullish.literal.text();
        // Quote the comparison as written, so `null == z` stays in that order.
        let written = self
            .single_line_source(self.span(lhs_span.start, rhs_span.end))
            .map_or_else(
                || {
                    let written_op = if comparison.negated { "!=" } else { "==" };
                    comparison.ordered(x, written_op, literal)
                },
                str::to_string,
            );
        self.error_at_with_help(
            self.span(lhs_span.start, rhs_span.end),
            format!(
                "`{written}` does not also match `{}`: `==` compares like `===`",
                comparison.nullish.literal.other().text()
            ),
            vec![
                either,
                format!("to test for `{literal}` alone, write `{strict}`"),
            ],
        );
        Some(())
    }

    /// Both sides are always nullish. TypeScript's `==` treats `null` and
    /// `undefined` as equal, so the comparison has one value, which the help
    /// names; a `void` operand with effects still runs, as a statement.
    fn reject_nullish_against_nullish(
        &mut self,
        op: BinOp,
        lhs: Span,
        rhs: Span,
        sides: [NullishOperand; 2],
    ) {
        let span = self.span(lhs.start, rhs.end);
        // A comparison written over several lines can't be quoted on one, so
        // the message names it without the source.
        let subject = self.single_line_source(span).map_or_else(
            || "this comparison".to_string(),
            |written| format!("`{written}`"),
        );
        let value = if op == BinOp::NotEq { "false" } else { "true" };
        let effects: Vec<String> = sides
            .iter()
            .filter_map(|side| side.effect)
            .map(|effect| {
                self.single_line_source(effect.operand).map_or_else(
                    || "the `void` operand's expression".to_string(),
                    |statement| format!("`{statement};`"),
                )
            })
            .collect();
        let help = if effects.is_empty() {
            format!("in TypeScript this is always `{value}`; write `{value}`")
        } else {
            format!(
                "in TypeScript this is always `{value}`; run {} {}, then use `{value}`",
                effects.join(" and "),
                if effects.len() > 1 {
                    "each as its own statement"
                } else {
                    "as its own statement"
                }
            )
        };
        self.error_at_with_help(
            span,
            format!("{subject} compares two nullish values: `==` compares like `===`"),
            vec![help],
        );
    }

    /// The strict comparison against the written nullish value. A `void`
    /// operand with effects stays as written, so the operand runs once.
    fn strict_suggestion(&self, comparison: &LooseComparison, x: &str) -> String {
        let eq = comparison.strict_op();
        match comparison.nullish.effect {
            Some(effect) => {
                let void = self.single_line_source(effect.void).unwrap_or("void expr");
                comparison.ordered(x, eq, void)
            }
            None => format!("{x} {eq} {}", comparison.nullish.literal.text()),
        }
    }

    /// "To test for either" names the operand twice, so one with effects is
    /// bound to a `const` first, and a `void` operand's expression runs as a
    /// statement of its own.
    fn either_suggestion(
        &mut self,
        comparison: &LooseComparison,
        operand: ExprId,
        x: &str,
    ) -> Option<String> {
        let mut steps = Vec::new();
        let tested = if self.repeats_without_effect(operand)? {
            x
        } else {
            steps.push(format!("bind `{x}` to a `const` (`const value = {x};`)"));
            "value"
        };
        if let Some(effect) = comparison.nullish.effect {
            let statement = self.single_line_source(effect.operand).unwrap_or("expr");
            let step = format!("run `{statement};` as its own statement");
            if comparison.nullish_first {
                steps.insert(0, step);
            } else {
                steps.push(step);
            }
        }
        let eq = comparison.strict_op();
        let joiner = if comparison.negated { "&&" } else { "||" };
        let both = format!("{tested} {eq} null {joiner} {tested} {eq} undefined");
        Some(if steps.is_empty() {
            format!("to test for either, write `{both}`")
        } else {
            format!(
                "to test for either, first {}, then write `{both}`",
                steps.join(", then ")
            )
        })
    }

    /// Whether naming `id` twice evaluates it twice with no effect: a literal,
    /// or a reference path.
    fn repeats_without_effect(&mut self, id: ExprId) -> Option<bool> {
        let unwrapped = self.unparenthesized(id)?;
        let expr = parse_arena_result(self.ast.try_expr(unwrapped), &mut self.fatal)?;
        if is_literal(&expr.kind) {
            return Some(true);
        }
        if self
            .nullish_operand(unwrapped)?
            .is_some_and(|nullish| nullish.effect.is_none())
        {
            return Some(true);
        }
        self.is_reference_path(id)
    }

    /// `null`, `undefined` or `void e`, looking through parentheses.
    fn nullish_operand(&mut self, id: ExprId) -> Option<Option<NullishOperand>> {
        let id = self.unparenthesized(id)?;
        let expr = parse_arena_result(self.ast.try_expr(id), &mut self.fatal)?;
        let span = expr.span;
        Some(match &expr.kind {
            ExprKind::Null => Some(NullishOperand {
                literal: Nullish::Null,
                effect: None,
            }),
            ExprKind::Identifier(ident) if ident.name == "undefined" => Some(NullishOperand {
                literal: Nullish::Undefined,
                effect: None,
            }),
            ExprKind::Void { operand } => {
                let operand_id = self.unparenthesized(*operand)?;
                let operand =
                    parse_arena_result(self.ast.try_expr(operand_id), &mut self.fatal)?.clone();
                // A literal or a reference path reads with no effect to keep.
                let effect_free =
                    is_literal(&operand.kind) || self.is_reference_path(operand_id)?;
                let effect = (!effect_free).then_some(VoidEffect {
                    void: span,
                    operand: operand.span,
                });
                Some(NullishOperand {
                    literal: Nullish::Undefined,
                    effect,
                })
            }
            _ => None,
        })
    }

    /// An identifier, `this`, or a `.field` chain on one: naming it twice evaluates
    /// it twice with no effect.
    fn is_reference_path(&mut self, id: ExprId) -> Option<bool> {
        let mut id = id;
        loop {
            match &parse_arena_result(self.ast.try_expr(id), &mut self.fatal)?.kind {
                ExprKind::Identifier(_) | ExprKind::This => return Some(true),
                ExprKind::FieldAccess { receiver, .. } => id = *receiver,
                ExprKind::Paren(inner) => id = *inner,
                _ => return Some(false),
            }
        }
    }

    fn unparenthesized(&mut self, id: ExprId) -> Option<ExprId> {
        let mut id = id;
        loop {
            match parse_arena_result(self.ast.try_expr(id), &mut self.fatal)?.kind {
                ExprKind::Paren(inner) => id = inner,
                _ => return Some(id),
            }
        }
    }

    fn single_line_source(&self, span: Span) -> Option<&'a str> {
        self.source
            .get(span.start as usize..span.end as usize)
            .filter(|text| !text.contains('\n'))
    }

    fn error_at_with_help(&mut self, span: Span, message: impl Into<String>, help: Vec<String>) {
        self.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            span,
            message: message.into(),
            help,
            notes: vec![],
        });
    }

    fn invariant_failure<T>(&mut self, message: &str) -> Option<T> {
        self.fatal.get_or_insert_with(|| CompilerFailure::Internal {
            stage: CompilerStage::Parse,
            span: None,
            message: message.into(),
        });
        self.pos = self.tokens.len();
        None
    }

    fn error_at_peek(&mut self, message: impl Into<String>) {
        let span = self.peek().span;
        self.error_at(span, message);
    }

    fn error_at_peek_with_help(&mut self, message: impl Into<String>, help: Vec<String>) {
        let span = self.peek().span;
        self.error_at_with_help(span, message, help);
    }

    fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }
}

pub(crate) fn is_property_name(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Identifier
            | TokenKind::BooleanLiteral(_)
            | TokenKind::NullLiteral
            | TokenKind::Let
            | TokenKind::Const
            | TokenKind::Function
            | TokenKind::If
            | TokenKind::Else
            | TokenKind::While
            | TokenKind::Do
            | TokenKind::For
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::Return
            | TokenKind::Switch
            | TokenKind::Case
            | TokenKind::Default
            | TokenKind::Void
            | TokenKind::Interface
            | TokenKind::Enum
            | TokenKind::In
            | TokenKind::Typeof
            | TokenKind::Import
            | TokenKind::Export
            | TokenKind::New
            | TokenKind::Try
            | TokenKind::Catch
            | TokenKind::Finally
            | TokenKind::Throw
            | TokenKind::Class
            | TokenKind::Extends
            | TokenKind::Implements
            | TokenKind::Super
            | TokenKind::This
    )
}

fn is_reserved_identifier_word(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::BooleanLiteral(_)
            | TokenKind::NullLiteral
            | TokenKind::Let
            | TokenKind::Const
            | TokenKind::Function
            | TokenKind::If
            | TokenKind::Else
            | TokenKind::While
            | TokenKind::Do
            | TokenKind::For
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::Return
            | TokenKind::Switch
            | TokenKind::Case
            | TokenKind::Default
            | TokenKind::Export
            | TokenKind::Void
            | TokenKind::Interface
            | TokenKind::Enum
            | TokenKind::In
            | TokenKind::Typeof
            | TokenKind::Import
            | TokenKind::New
            | TokenKind::Try
            | TokenKind::Catch
            | TokenKind::Finally
            | TokenKind::Throw
            | TokenKind::Class
            | TokenKind::Extends
            | TokenKind::Implements
            | TokenKind::Super
            | TokenKind::This
    )
}

/// Which statement a `{ … }` specifier list belongs to. An import binds local
/// names, which strict mode restricts; an export's are module export names,
/// which it doesn't.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SpecifierList {
    Import,
    Export,
}

impl SpecifierList {
    fn noun(self) -> &'static str {
        match self {
            SpecifierList::Import => "import",
            SpecifierList::Export => "export",
        }
    }
}

/// Words strict mode reserves that Submilli otherwise lexes as identifiers: they
/// can't name a binding or a type, but stay valid as property names and modifiers.
/// (`implements`, `interface` and `let` are keywords already.)
const STRICT_MODE_RESERVED_WORDS: [&str; 6] = [
    "package",
    "private",
    "protected",
    "public",
    "static",
    "yield",
];

fn reserved_keyword_rename_example(keyword: &str) -> &'static str {
    match keyword {
        "default" => "defaultValue",
        _ => "valueName",
    }
}

fn mixed_logical(prev: BinOp, next: BinOp) -> bool {
    let prev_logical = matches!(prev, BinOp::Or | BinOp::And);
    let next_logical = matches!(next, BinOp::Or | BinOp::And);
    let prev_nullish = matches!(prev, BinOp::NullishCoalesce);
    let next_nullish = matches!(next, BinOp::NullishCoalesce);
    (prev_logical && next_nullish) || (prev_nullish && next_logical)
}

/// A logical operator as written. Called only for `||`, `&&` and `??`.
fn logical_symbol(op: BinOp) -> &'static str {
    match op {
        BinOp::And => "&&",
        BinOp::NullishCoalesce => "??",
        _ => "||",
    }
}

/// Spells out both groupings in the order the operators were written. Called
/// only for pairs `mixed_logical` accepts, so the non-`??` operator is `||` or `&&`.
fn mixed_logical_help(prev: BinOp, next: BinOp) -> String {
    let (first, second) = (logical_symbol(prev), logical_symbol(next));
    format!(
        "add parentheses to choose the grouping: `(a {first} b) {second} c` or `a {first} (b {second} c)`"
    )
}

/// The operator of a prefix unary expression, as written.
fn unary_operator_text(kind: &ExprKind) -> Option<&'static str> {
    Some(match kind {
        ExprKind::Unary { op: UnOp::Not, .. } => "!",
        ExprKind::Unary {
            op: UnOp::BitNot, ..
        } => "~",
        ExprKind::Unary { op: UnOp::Neg, .. } => "-",
        ExprKind::Unary { op: UnOp::Pos, .. } => "+",
        ExprKind::Typeof { .. } => "typeof",
        ExprKind::Delete { .. } => "delete",
        ExprKind::Void { .. } => "void",
        _ => return None,
    })
}

fn unary_power_help(operator: &str) -> String {
    let gap = if operator.len() > 1 { " " } else { "" };
    format!(
        "choose the grouping explicitly: `({operator}{gap}x) ** 2` or `{operator}{gap}(x ** 2)`"
    )
}

const LOGICAL_AND_PREC: u8 = 2;

/// The bindings a lowered `for…in` declares. `#` cannot start a source
/// identifier, so neither can clash with a user's name.
const FOR_IN_OBJECT: &str = "#for_in_object";
const FOR_IN_KEY: &str = "#for_in_key";

/// The `for…in` object, held in a variable so it is evaluated once.
struct HeldForInObject {
    name: Ident,
    statement: StmtId,
}

/// One side of a loose comparison that is always nullish.
#[derive(Clone, Copy)]
struct NullishOperand {
    literal: Nullish,
    /// Set for `void e` when `e` is not a literal and may have effects.
    effect: Option<VoidEffect>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Nullish {
    Null,
    Undefined,
}

impl Nullish {
    fn text(self) -> &'static str {
        match self {
            Nullish::Null => "null",
            Nullish::Undefined => "undefined",
        }
    }

    /// The nullish value a loose comparison against `self` fails to match.
    fn other(self) -> Self {
        match self {
            Nullish::Null => Nullish::Undefined,
            Nullish::Undefined => Nullish::Null,
        }
    }
}

/// A rejected `x == null`-style comparison, as written.
struct LooseComparison {
    nullish: NullishOperand,
    /// Whether the nullish side is written first, as in `null == x`.
    nullish_first: bool,
    /// `!=` rather than `==`.
    negated: bool,
}

impl LooseComparison {
    fn strict_op(&self) -> &'static str {
        if self.negated { "!==" } else { "===" }
    }

    /// `x op nullish`, in the order the comparison was written.
    fn ordered(&self, x: &str, op: &str, nullish: &str) -> String {
        if self.nullish_first {
            format!("{nullish} {op} {x}")
        } else {
            format!("{x} {op} {nullish}")
        }
    }
}

#[derive(Clone, Copy)]
struct VoidEffect {
    /// The whole `void e`.
    void: Span,
    /// The `e`, without enclosing parentheses.
    operand: Span,
}

fn is_literal(kind: &ExprKind) -> bool {
    matches!(
        kind,
        ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::Boolean(_)
            | ExprKind::Null
    )
}

/// What `Parser::check_parameter_order` needs from either kind of parameter list.
struct ParamOrder<'p> {
    optional: bool,
    /// Neither optional, defaulted, nor rest.
    required: bool,
    /// `None` for a destructuring pattern.
    name: Option<&'p str>,
    span: Span,
}

impl<'p> ParamOrder<'p> {
    fn of_param(param: &'p ParamDecl) -> Self {
        let (name, span) = match &param.pattern {
            Some(binding) => (None, binding.span()),
            None => (Some(param.name.name.as_str()), param.name.span),
        };
        Self {
            optional: param.optional,
            required: !param.is_omittable() && !param.rest,
            name,
            span,
        }
    }

    fn of_field(field: &'p TypeAnnotationField) -> Self {
        Self {
            optional: field.optional,
            required: !field.optional && !field.rest,
            name: Some(field.name.name.as_str()),
            span: field.name.span,
        }
    }
}

/// A binary operator at the cursor, which may span several tokens.
struct BinaryToken {
    op: BinOp,
    precedence: u8,
    tokens: usize,
}

/// `<<`, `>>`, `>>>` or their compound assignments, read from adjacent angle tokens.
struct ShiftToken {
    op: BinOp,
    tokens: usize,
    /// The operator ends in `=`: `<<=`, `>>=`, `>>>=`.
    assignment: bool,
}

impl ShiftToken {
    fn new(op: BinOp, tokens: usize, assignment: bool) -> Self {
        Self {
            op,
            tokens,
            assignment,
        }
    }
}

/// Between relational (7) and additive (9) in the `peek_binop` table.
const SHIFT_PRECEDENCE: u8 = 8;

#[derive(Clone, Copy, PartialEq)]
enum TupleElementLabel {
    None,
    /// `name: T`
    Required,
    /// `name?: T`
    Optional,
}

fn peek_binop(kind: &TokenKind) -> Option<(BinOp, u8)> {
    Some(match kind {
        TokenKind::QuestionQuestion => (BinOp::NullishCoalesce, 0),
        TokenKind::PipePipe => (BinOp::Or, 1),
        TokenKind::AmpAmp => (BinOp::And, LOGICAL_AND_PREC),
        TokenKind::Pipe => (BinOp::BitOr, 3),
        TokenKind::Caret => (BinOp::BitXor, 4),
        TokenKind::Amp => (BinOp::BitAnd, 5),
        TokenKind::EqEqEq | TokenKind::EqEq => (BinOp::Eq, 6),
        TokenKind::BangEqEq | TokenKind::BangEq => (BinOp::NotEq, 6),
        TokenKind::LessThan => (BinOp::Lt, 7),
        TokenKind::GreaterThan => (BinOp::Gt, 7),
        TokenKind::LessEquals => (BinOp::Le, 7),
        TokenKind::GreaterEquals => (BinOp::Ge, 7),
        TokenKind::In => (BinOp::In, 7),
        // Shifts take `SHIFT_PRECEDENCE` (8); they span several angle tokens, so
        // `Parser::peek_shift` recognizes them rather than this table.
        TokenKind::Plus => (BinOp::Add, 9),
        TokenKind::Minus => (BinOp::Sub, 9),
        TokenKind::Star => (BinOp::Mul, 10),
        TokenKind::Slash => (BinOp::Div, 10),
        TokenKind::Percent => (BinOp::Rem, 10),
        // `**` recurses with `prec` not `prec + 1` — that's what makes it right-associative.
        TokenKind::StarStar => (BinOp::Pow, 11),
        _ => return None,
    })
}

/// After `as` or `satisfies`, a token that can only extend or end an operand, never
/// begin a type. `[` counts, as TypeScript reads `delete as [0]` as an index, so a
/// tuple cast of a binding named `delete` needs parentheses.
fn cannot_start_type(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Dot
            | TokenKind::QuestionDot
            | TokenKind::LeftBracket
            | TokenKind::Bang
            | TokenKind::Semicolon
            | TokenKind::RightParen
            | TokenKind::RightBrace
            | TokenKind::Comma
            | TokenKind::Eof
    )
}

/// The lowest precedence the right operand of `op` may contain. `**` is
/// right-associative, so it recurses at its own level. An operand of `??` may
/// not be an unparenthesized `||` / `&&` expression, so it stops below them too.
fn right_operand_min_prec(op: BinOp, prec: u8) -> u8 {
    match op {
        BinOp::Pow => prec,
        BinOp::NullishCoalesce => LOGICAL_AND_PREC + 1,
        _ => prec + 1,
    }
}

fn compound_op_for_token(kind: &TokenKind) -> Option<BinOp> {
    Some(match kind {
        TokenKind::PlusEquals => BinOp::Add,
        TokenKind::MinusEquals => BinOp::Sub,
        TokenKind::StarEquals => BinOp::Mul,
        TokenKind::SlashEquals => BinOp::Div,
        TokenKind::PercentEquals => BinOp::Rem,
        TokenKind::StarStarEquals => BinOp::Pow,
        TokenKind::AmpEquals => BinOp::BitAnd,
        TokenKind::PipeEquals => BinOp::BitOr,
        TokenKind::CaretEquals => BinOp::BitXor,
        _ => return None,
    })
}

fn is_assign_lookahead(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Equals) || compound_op_for_token(kind).is_some()
}

/// Parser productions use `None` for recovery; arena errors also latch a fatal
/// cause so speculative parsing cannot turn them into ordinary syntax errors.
fn parse_arena_result<T>(
    result: Result<T, crate::arena::ArenaError>,
    fatal: &mut Option<CompilerFailure>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            fatal.get_or_insert_with(|| error.into_compiler_failure(CompilerStage::Parse));
            None
        }
    }
}

/// Whether a rest parameter's annotation names an array: `T[]`, or `readonly T[]`.
fn is_rest_array_annotation(ty: &crate::TypeAnnotation) -> bool {
    use crate::ast::TypeAnnotationKind;
    match &ty.kind {
        TypeAnnotationKind::Array(_) => true,
        TypeAnnotationKind::Readonly(inner) => matches!(inner.kind, TypeAnnotationKind::Array(_)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_ERRORS, MAX_PARSE_DEPTH, Parser, parse};
    use crate::source::Sources;
    use crate::{Asi, Ast, ExprKind, FileId, ImportKind, StmtKind, Token, TokenKind, diagnostics};

    const F: FileId = FileId(0);

    #[test]
    fn for_in_destructuring_reports_the_invalid_head() {
        for declaration in ["let ", "const ", ""] {
            for pattern in [
                "[a, b]",
                "{a, b}",
                "[a, ...rest]",
                "{a: [b]}",
                "[a = 'x' in {}]",
                "{a = (1 < 2)}",
                "{['a']: a}",
            ] {
                let source = format!("for ({declaration}{pattern} in []) {{}}");
                let (_, diagnostics) = parse_str(&source);
                assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
                let diagnostic = diagnostics.first().expect("a pattern is invalid in for…in");
                assert_eq!(
                    diagnostic.message,
                    "The left-hand side of a 'for...in' statement cannot be a destructuring pattern.",
                    "{source}: {diagnostics:?}"
                );
                assert_eq!(
                    diagnostic.span.start as usize,
                    source.find(pattern).unwrap()
                );
                assert!(diagnostic.help.iter().any(|h| h.contains("obj[k]")));
                assert!(
                    diagnostic
                        .help
                        .iter()
                        .any(|h| h.contains("Object.entries(obj)"))
                );
                assert!(
                    !diagnostics
                        .iter()
                        .any(|d| d.message.contains("must be initialized"))
                );
            }
        }
    }

    #[test]
    fn unfinished_for_in_patterns_report_syntax_errors() {
        for source in ["for (let [a in []", "for (const {a in []", "for ([a"] {
            let (_, diagnostics) = parse_str(source);
            assert!(!diagnostics.is_empty(), "{source}");
        }
    }

    #[test]
    fn for_in_destructuring_recovery_preserves_loop_boundaries() {
        for body in ["{}", "{ const [local] = [1]; break; }", ";"] {
            let source = format!(
                "function main(): void {{
                    for (let [a] in []) {{ for (const [b] in {{}}) {body} }}
                    for (const {{a}} in {{}}) {body}
                    for (let [a] in []) for (const [b] in {{}}) {body}
                    const after = 1;
                }}"
            );
            let (ast, diagnostics) = parse_str(&source);
            assert_eq!(diagnostics.len(), 5, "{source}: {diagnostics:?}");
            assert!(
                diagnostics.iter().all(|d| d.message
                    == "The left-hand side of a 'for...in' statement cannot be a destructuring pattern.")
            );
            let main = ast.try_stmt(ast.top_level[0]).unwrap();
            let StmtKind::Function { body, .. } = main.kind else {
                panic!("expected main function");
            };
            let StmtKind::Block(ref statements) = ast.try_stmt(body).unwrap().kind else {
                panic!("expected function body");
            };
            assert_eq!(statements.len(), 4, "all sibling statements are preserved");
            assert!(matches!(
                ast.try_stmt(statements[3]).unwrap().kind,
                StmtKind::Const { .. }
            ));
        }
    }

    #[test]
    fn for_in_head_scanning_handles_deep_and_unfinished_patterns_iteratively() {
        for opening in ['[', '{'] {
            let closing = if opening == '[' { ']' } else { '}' };
            let pattern = opening.to_string().repeat(4096) + &closing.to_string().repeat(4096);
            let source = format!("{pattern} in obj");
            let parser = parser_from_source(&source);
            let in_at = parser.scan_for_in_head().expect("balanced pattern head");
            assert!(matches!(parser.tokens[in_at].kind, TokenKind::In));
            let source = format!("let {pattern} of obj");
            assert!(parser_from_source(&source).scan_for_of_shape());

            let source = opening.to_string().repeat(4096);
            assert!(parser_from_source(&source).scan_for_in_head().is_none());
            let source = format!("let {source}");
            assert!(!parser_from_source(&source).scan_for_of_shape());
        }
    }

    #[test]
    fn index_key_type_does_not_disrupt_initializer_parsing() {
        let (ast, diagnostics) =
            parse_str("const byId: { [id: boolean]: string } = {}; const next = 1;");
        assert!(
            diagnostics.is_empty(),
            "key-domain errors belong to typechecking: {diagnostics:?}"
        );
        assert_eq!(ast.top_level.len(), 2);
    }

    #[test]
    fn malformed_direct_token_streams_return_typed_failures() {
        use crate::compiler_error::CompilerFailure;
        for tokens in [
            Vec::new(),
            vec![Token::new(
                TokenKind::Identifier,
                crate::Span::new(F, 0, 2).unwrap(),
            )],
            vec![
                Token::new(
                    TokenKind::Identifier,
                    crate::Span {
                        file: F,
                        start: 1,
                        end: 2,
                    },
                ),
                Token::new(TokenKind::Eof, crate::Span::new(F, 2, 2).unwrap()),
            ],
            vec![
                Token::new(TokenKind::Eof, crate::Span::at(F)),
                Token::new(TokenKind::Eof, crate::Span::at(F)),
            ],
            vec![
                Token::new(
                    TokenKind::Identifier,
                    crate::Span {
                        file: F,
                        start: 2,
                        end: 0,
                    },
                ),
                Token::new(TokenKind::Eof, crate::Span::new(F, 2, 2).unwrap()),
            ],
            vec![Token::new(TokenKind::Eof, crate::Span::at(FileId(9)))],
        ] {
            let error = super::parse_checked("é", tokens, F).expect_err("invalid token metadata");
            assert!(matches!(
                error.fatal,
                Some(CompilerFailure::Internal { .. })
            ));
        }
    }

    #[test]
    fn malformed_documentation_metadata_returns_a_fatal_error() {
        let source = "/** hello */ function main(): void {}";
        let valid = tokens_of(source);
        for doc in [
            crate::RawDoc {
                text: "/** hi */".into(),
                span: crate::Span {
                    file: F,
                    start: u32::MAX,
                    end: u32::MAX,
                },
            },
            crate::RawDoc {
                text: "/** different */".into(),
                span: crate::Span::new(F, 0, 12).unwrap(),
            },
            crate::RawDoc {
                text: "/** hello */".into(),
                span: crate::Span::new(FileId(9), 0, 12).unwrap(),
            },
        ] {
            let mut tokens = valid.clone();
            tokens[0].leading_doc = Some(doc);
            let error = super::parse_checked(source, tokens, F).expect_err("invalid doc metadata");
            assert!(error.to_string().contains("documentation metadata"));
        }
        assert!(super::parse_checked(source, valid, F).is_ok());
    }

    #[test]
    fn invalid_parser_dispatch_survives_diagnostic_rollback() {
        let mut parser = parser_from_source("let x = 1;");
        assert!(parser.try_parse_type_args_only().is_none());
        parser.diagnostics.clear();
        assert!(parser.fatal.is_some());
        assert!(parser.parse_expression().is_none());
    }

    #[test]
    fn invalid_arena_read_stops_parser_and_survives_diagnostic_rollback() {
        use crate::{
            ExprId,
            compiler_error::{CompilerFailure, CompilerStage},
        };
        let mut parser = parser_from_source("let x = 1;");
        assert!(parser.statement_kind_for(ExprId(u32::MAX)).is_none());
        assert!(matches!(
            parser.fatal,
            Some(CompilerFailure::Internal {
                stage: CompilerStage::Parse,
                span: None,
                ..
            })
        ));
        parser.diagnostics.clear();
        let position = parser.pos;
        assert!(parser.parse_statement().is_none());
        parser.recover();
        assert_eq!(parser.pos, position);
        assert!(parser.ast.expr_ids().unwrap().next().is_none());
    }

    fn tokens_of(source: &str) -> Vec<Token> {
        let mut asi = Asi::new(source, crate::FileId(0));
        let mut tokens = Vec::new();
        loop {
            let tok = asi.next_token();
            let is_eof = matches!(tok.kind, TokenKind::Eof);
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        let diags = asi.into_diagnostics();
        assert!(diags.is_empty(), "unexpected lexer diagnostics: {diags:?}");
        tokens
    }

    fn parse_str(source: &str) -> (Ast, Vec<crate::Diagnostic>) {
        parse(source, tokens_of(source), crate::FileId(0))
    }

    fn parser_from_source(source: &str) -> Parser<'_> {
        Parser {
            source,
            tokens: tokens_of(source),
            split_type_tokens: Vec::new(),
            file: F,
            pos: 0,
            ast: Ast::new(),
            diagnostics: Vec::new(),
            block_depth: 0,
            class_member_body_depth: 0,
            function_expression_body_depth: 0,
            in_function_declaration: false,
            recursion_depth: 0,
            recursion_limit_span: None,
            resume_at_next_member: false,
            last_as_type_end: None,
            trailing_declarators: Vec::new(),
            eof: Token::new(
                TokenKind::Eof,
                crate::Span::new(F, source.len() as u32, source.len() as u32).unwrap(),
            ),
            fatal: None,
        }
    }

    #[test]
    fn recursion_budget_accepts_boundary_and_restores_depth() {
        let source = format!("{}true", "!".repeat(MAX_PARSE_DEPTH - 1));
        let mut parser = parser_from_source(&source);
        assert!(parser.parse_unary().is_some());
        assert_eq!(parser.recursion_depth, 0);
        assert!(parser.recursion_limit_span.is_none());

        let source = format!("{}true", "!".repeat(MAX_PARSE_DEPTH));
        let mut parser = parser_from_source(&source);
        assert!(parser.parse_unary().is_none());
        assert_eq!(parser.recursion_depth, 0);
        assert!(parser.recursion_limit_span.is_some());
    }

    #[test]
    fn parse_empty_input() {
        let (ast, diags) = parse_str("");
        assert!(diags.is_empty());
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn any_type_is_rejected() {
        // `any` is not supported — the parser rejects it in every type position
        // (annotation, cast target, array/generic element) and points to the fix.
        for src in [
            "function main(): void { const x: any = 1; }",
            "function main(): void { const x = 1 as any; }",
            "function main(): void { const x: any[] = []; }",
        ] {
            let (_ast, diags) = parse_str(src);
            assert!(
                diags
                    .iter()
                    .any(|d| d.message.contains("`any` is not supported")),
                "expected an `any` rejection for {src:?}, got: {diags:?}",
            );
            assert!(
                diags
                    .iter()
                    .any(|d| d.help.iter().any(|h| h.contains("`unknown`"))),
                "expected the fix-shape help for {src:?}, got: {diags:?}",
            );
        }
    }

    #[test]
    fn any_catch_binding_help_suggests_catch_forms() {
        // `unknown` is not a valid catch binding type, so the general `any`
        // help would send the reader to a second error.
        let (_ast, diags) = parse_str("function main(): void { try { } catch (e: any) { } }");
        let any_diags: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("`any` is not supported"))
            .collect();
        assert_eq!(any_diags.len(), 1, "got: {diags:?}");
        assert!(
            any_diags[0].help.iter().any(|h| h.contains("`catch (e)`")),
            "got: {diags:?}"
        );
        assert!(
            !any_diags[0].help.iter().any(|h| h.contains("`unknown`")),
            "got: {diags:?}"
        );
    }

    #[test]
    fn arrow_return_type_scanner_matches_type_grammar() {
        // Every form the annotation grammar accepts must also be accepted by
        // the arrow-disambiguator's lookahead (scan_past_type_annotation):
        // a miss there turns a valid arrow into `expected expression`.
        // When adding a type form to parse_type_array, add a row here.
        for ty in [
            "number",
            "void",
            "null",
            "ns.Foo",
            "Map<string, number>",
            "ns.Foo<string>[]",
            "number[]",
            "[number, number]",
            "[number, [string, boolean]]",
            "[number, string][]",
            "{ a: number }",
            "{ a: number }[]",
            "\"on\" | \"off\"",
            "1 | 2",
            "Point | null",
            "| number | string",
            "(n: number) => number",
            "(n: number) => [number, number]",
            "readonly number[]",
            "readonly number[][]",
            "readonly [number, string]",
            "readonly number[] | null",
            "[first: number, second: string]",
            "[new: number, string]",
            "keyof { a: number }",
        ] {
            let annotation = format!("function f(): void {{ const a: {ty} = x; }}");
            let (_ast, diags) = parse_str(&annotation);
            assert!(
                diags.is_empty(),
                "annotation grammar rejected {ty:?}: {diags:?}",
            );

            let arrow = format!("function f(): void {{ const g = (): {ty} => x; }}");
            let (_ast, diags) = parse_str(&arrow);
            assert!(
                diags.is_empty(),
                "arrow lookahead rejected return type {ty:?}: {diags:?}",
            );
        }

        // Type-predicate returns ride the same scanner.
        for predicate in ["v is string", "asserts v is string", "asserts v"] {
            let src = format!("function f(): void {{ const g = (v: unknown): {predicate} => x; }}");
            let (_ast, diags) = parse_str(&src);
            assert!(
                diags.is_empty(),
                "arrow lookahead rejected predicate return {predicate:?}: {diags:?}",
            );
        }
    }

    #[test]
    fn bare_semicolons_are_silent_empty_statements() {
        let (ast, diags) = parse_str(";");
        assert!(diags.is_empty());
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn parse_single_non_expression_token_errors() {
        let (ast, diags) = parse_str("}");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Expression expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn recovery_across_many_bad_starts() {
        let (ast, diags) = parse_str("} } } x;");
        assert_eq!(diags.len(), 3);
        for d in &diags {
            assert_eq!(d.message, "Expression expected.");
        }
        assert_eq!(ast.top_level.len(), 1);
    }

    #[test]
    fn recovery_consumes_semicolon() {
        let mut p = parser_from_source("foo ;");
        p.error_at_peek("test");
        p.recover();
        assert!(matches!(
            p.peek().kind,
            TokenKind::Semicolon | TokenKind::Eof
        ));
        assert!(matches!(p.peek().kind, TokenKind::Eof));
    }

    #[test]
    fn recovery_stops_at_right_brace() {
        let mut p = parser_from_source("foo }");
        p.error_at_peek("test");
        p.recover();
        assert!(matches!(p.peek().kind, TokenKind::RightBrace));
    }

    #[test]
    fn recovery_stops_at_let_keyword() {
        let mut p = parser_from_source("foo let x");
        p.error_at_peek("test");
        p.recover();
        assert!(matches!(p.peek().kind, TokenKind::Let));
    }

    #[test]
    fn recovery_stops_at_function_keyword() {
        let mut p = parser_from_source("foo function bar");
        p.error_at_peek("test");
        p.recover();
        assert!(matches!(p.peek().kind, TokenKind::Function));
    }

    #[test]
    fn error_cap_at_20() {
        let source = "} ".repeat(25);
        let (_, diags) = parse_str(&source);
        assert_eq!(diags.len(), MAX_ERRORS);
    }

    #[test]
    fn driver_makes_progress_past_unmatched_brace() {
        let (ast, diags) = parse_str("} x;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Expression expected.");
        assert_eq!(ast.top_level.len(), 1);
    }

    #[test]
    fn snapshot_multi_error_render() {
        let source = "foo bar;\nbaz qux;\nhello world;";
        let (_, diags) = parse_str(source);
        let (sources, _) = Sources::single("script.subm", source).unwrap();
        let rendered: String = diags
            .iter()
            .map(|d| diagnostics::render(d, &sources))
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!(rendered);
    }

    fn single_stmt(ast: &Ast) -> &crate::Stmt {
        assert_eq!(ast.top_level.len(), 1);
        ast.try_stmt(ast.top_level[0]).unwrap()
    }

    fn expr_of_single_stmt(ast: &Ast) -> &crate::Expr {
        let stmt = single_stmt(ast);
        match stmt.kind {
            crate::StmtKind::Expr(id) => ast.try_expr(id).unwrap(),
            _ => panic!("expected expression statement, got {:?}", stmt.kind),
        }
    }

    #[test]
    fn parse_number_literal() {
        let (ast, diags) = parse_str("42;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        assert_eq!(expr.kind, crate::ExprKind::Number(42.0));
        assert_eq!(expr.span, crate::Span::new(F, 0, 2).unwrap());
    }

    #[test]
    fn parse_string_literal() {
        let (ast, diags) = parse_str(r#""s";"#);
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        assert_eq!(expr.kind, crate::ExprKind::String("s".to_string()));
        assert_eq!(expr.span, crate::Span::new(F, 0, 3).unwrap());
    }

    #[test]
    fn parse_boolean_true() {
        let (ast, diags) = parse_str("true;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        assert_eq!(expr.kind, crate::ExprKind::Boolean(true));
        assert_eq!(expr.span, crate::Span::new(F, 0, 4).unwrap());
    }

    #[test]
    fn parse_boolean_false() {
        let (ast, diags) = parse_str("false;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        assert_eq!(expr.kind, crate::ExprKind::Boolean(false));
        assert_eq!(expr.span, crate::Span::new(F, 0, 5).unwrap());
    }

    #[test]
    fn parse_null_literal() {
        let (ast, diags) = parse_str("null;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        assert_eq!(expr.kind, crate::ExprKind::Null);
        assert_eq!(expr.span, crate::Span::new(F, 0, 4).unwrap());
    }

    #[test]
    fn parse_identifier() {
        let (ast, diags) = parse_str("x;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        assert!(matches!(expr.kind, crate::ExprKind::Identifier(_)));
        assert_eq!(expr.span, crate::Span::new(F, 0, 1).unwrap());
    }

    #[test]
    fn reserved_keywords_remain_invalid_declaration_names() {
        let (_ast, diags) = parse_str("function default(): void {}");
        assert_eq!(diags.len(), 1, "{diags:#?}");
        assert_eq!(
            diags[0].message,
            "Identifier expected. 'default' is a reserved word that cannot be used here."
        );
        assert!(
            diags[0]
                .help
                .iter()
                .any(|h| h == "rename it, for example: `defaultValue`"),
            "expected rename help, got: {diags:?}"
        );
    }

    #[test]
    fn eval_and_arguments_cannot_name_bindings() {
        let bindings = [
            ("let arguments = 1;", "arguments"),
            ("const [eval] = [1];", "eval"),
            ("const { a: eval } = { a: 1 };", "eval"),
            ("const { eval } = { eval: 1 };", "eval"),
            ("const [...arguments] = [1];", "arguments"),
            ("function eval(): void {}", "eval"),
            ("function f(arguments: number): void {}", "arguments"),
            ("const f = arguments => arguments;", "arguments"),
            ("const f = (...eval: number[]) => 1;", "eval"),
            ("const f = function eval(): void {};", "eval"),
            ("for (const eval of [1]) {}", "eval"),
            ("try {} catch (arguments) {}", "arguments"),
            ("type F = (eval: number) => void;", "eval"),
            ("type G = (...arguments: number[]) => void;", "arguments"),
            ("type H = { [eval: string]: number };", "eval"),
        ];
        for (source, word) in bindings {
            let (_ast, diags) = parse_str(source);
            assert!(
                diags
                    .iter()
                    .any(|d| d.message.starts_with(&format!("Invalid use of '{word}'."))),
                "{source}: {diags:#?}"
            );
        }
    }

    #[test]
    fn eval_and_arguments_still_name_types_and_properties() {
        for source in [
            "class eval {}",
            "interface arguments { eval: number }",
            "type eval = number;",
            "enum arguments { eval }",
            "const o = { eval: 1, arguments: 2 };",
            "import { eval } from \"./m\";",
        ] {
            let (_ast, diags) = parse_str(source);
            assert!(diags.is_empty(), "{source}: {diags:#?}");
        }
    }

    #[test]
    fn reserved_keywords_remain_invalid_parameter_names() {
        let (_ast, diags) = parse_str("function f(default: string): void {}");
        assert_eq!(diags.len(), 1, "{diags:#?}");
        assert_eq!(
            diags[0].message,
            "Identifier expected. 'default' is a reserved word that cannot be used here."
        );
        assert!(
            diags[0]
                .help
                .iter()
                .any(|h| h == "rename it, for example: `defaultValue`"),
            "expected rename help, got: {diags:?}"
        );
    }

    #[test]
    fn contextual_keywords_are_valid_names() {
        for src in [
            "const type = \"x\";",
            "const from = 1;",
            "let of = 2;",
            "const as = 3;",
            "const is = 4;",
            "function f(from: string): void {}",
        ] {
            let (_ast, diags) = parse_str(src);
            assert!(
                diags.is_empty(),
                "unexpected diagnostics for {src:?}: {diags:#?}"
            );
        }
    }

    #[test]
    fn type_alias_dispatch_table() {
        let (ast, diags) = parse_str("type X = number;");
        assert!(diags.is_empty(), "{diags:#?}");
        assert!(matches!(
            ast.try_stmt(ast.top_level[0]).unwrap().kind,
            crate::StmtKind::TypeAliasDecl { .. }
        ));

        // A binding named `type` keeps expression/assignment statements working.
        for src in ["type = 5;", "type;", "type(1);", "type < 3;", "type.foo;"] {
            let (ast, diags) = parse_str(src);
            assert!(
                diags.is_empty(),
                "unexpected diagnostics for {src:?}: {diags:#?}"
            );
            assert!(
                !matches!(
                    ast.try_stmt(ast.top_level[0]).unwrap().kind,
                    crate::StmtKind::TypeAliasDecl { .. }
                ),
                "{src:?} must not parse as a type alias"
            );
        }

        let (_ast, diags) = parse_str("type X;");
        assert!(
            diags.iter().any(|d| d.message == "'=' expected."),
            "bare `type X` should commit to the alias diagnostic, got: {diags:#?}"
        );
    }

    #[test]
    fn export_type_alias_dispatch() {
        let (ast, diags) = parse_str("export type X = number;");
        assert!(diags.is_empty(), "{diags:#?}");
        assert_eq!(ast.exported_decls.len(), 1);
        assert!(matches!(
            ast.try_stmt(ast.exported_decls[0].stmt).unwrap().kind,
            crate::StmtKind::TypeAliasDecl { .. }
        ));

        let (_ast, diags) = parse_str("export type = 5;");
        assert!(
            diags
                .iter()
                .any(|d| d.message == "Declaration or statement expected."),
            "`export type = 5` must not become an exported assignment, got: {diags:#?}"
        );
    }

    #[test]
    fn parse_paren_simple() {
        let (ast, diags) = parse_str("(x);");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::Paren(inner_id) = expr.kind else {
            panic!("expected Paren, got {:?}", expr.kind);
        };
        assert_eq!(expr.span, crate::Span::new(F, 0, 3).unwrap());
        let inner = ast.try_expr(inner_id).unwrap();
        assert!(matches!(inner.kind, crate::ExprKind::Identifier(_)));
        assert_eq!(inner.span, crate::Span::new(F, 1, 2).unwrap());
    }

    #[test]
    fn parse_paren_nested() {
        let (ast, diags) = parse_str("((x));");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let crate::ExprKind::Paren(mid_id) = outer.kind else {
            panic!("expected outer Paren");
        };
        assert_eq!(outer.span, crate::Span::new(F, 0, 5).unwrap());
        let mid = ast.try_expr(mid_id).unwrap();
        let crate::ExprKind::Paren(inner_id) = mid.kind else {
            panic!("expected inner Paren");
        };
        assert_eq!(mid.span, crate::Span::new(F, 1, 4).unwrap());
        let inner = ast.try_expr(inner_id).unwrap();
        assert!(matches!(inner.kind, crate::ExprKind::Identifier(_)));
        assert_eq!(inner.span, crate::Span::new(F, 2, 3).unwrap());
    }

    #[test]
    fn parse_sequence_of_atoms() {
        let (ast, diags) = parse_str(r#"42; "hi"; true; null; x; (x);"#);
        assert!(diags.is_empty());
        assert_eq!(ast.top_level.len(), 6);
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn missing_semicolon_after_expression() {
        let (ast, diags) = parse_str("42 43");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "';' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn empty_paren_diagnoses() {
        let (ast, diags) = parse_str("();");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Expression expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn unterminated_paren_diagnoses() {
        let (ast, diags) = parse_str("(x;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "')' expected.");
        assert!(ast.top_level.is_empty());
    }

    fn binary(e: &crate::Expr) -> (crate::BinOp, crate::ExprId, crate::ExprId) {
        match e.kind {
            crate::ExprKind::Binary { op, lhs, rhs } => (op, lhs, rhs),
            _ => panic!("expected Binary, got {:?}", e.kind),
        }
    }

    #[test]
    fn parse_binary_add() {
        let (ast, diags) = parse_str("a + b;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Add);
        assert!(matches!(
            ast.try_expr(lhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(outer.span, crate::Span::new(F, 0, 5).unwrap());
    }

    #[test]
    fn bitwise_precedence_and_shift_adjacency() {
        let (ast, diags) = parse_str("a | b ^ c & d == e >> f + g;");
        assert!(diags.is_empty(), "{diags:?}");
        let (op, _, mut rhs) = binary(expr_of_single_stmt(&ast));
        assert_eq!(op, crate::BinOp::BitOr);
        for expected in [
            crate::BinOp::BitXor,
            crate::BinOp::BitAnd,
            crate::BinOp::Eq,
            crate::BinOp::Shr,
            crate::BinOp::Add,
        ] {
            let (op, _, next) = binary(ast.try_expr(rhs).unwrap());
            assert_eq!(op, expected);
            rhs = next;
        }
        for source in ["a > > b;", "a >/*gap*/> b;", "a < < b;"] {
            let (_, diags) = parse_str(source);
            assert!(!diags.is_empty(), "{source}");
        }
    }

    #[test]
    fn bitwise_shift_assignment_span() {
        let (ast, diags) = parse_str("a >>>= b;");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::CompoundAssign { op, op_span, .. } = single_stmt(&ast).kind else {
            panic!("expected assignment");
        };
        assert_eq!(op, crate::BinOp::UnsignedShr);
        assert_eq!(op_span, crate::Span::new(F, 2, 6).unwrap());
    }

    #[test]
    fn precedence_mul_binds_tighter_than_add() {
        let (ast, diags) = parse_str("a + b * c;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Add);
        assert!(matches!(
            ast.try_expr(lhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        let (rop, rlhs, rrhs) = binary(ast.try_expr(rhs).unwrap());
        assert_eq!(rop, crate::BinOp::Mul);
        assert!(matches!(
            ast.try_expr(rlhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(matches!(
            ast.try_expr(rrhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn precedence_mul_left_of_add() {
        let (ast, diags) = parse_str("a * b + c;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Add);
        let (lop, ..) = binary(ast.try_expr(lhs).unwrap());
        assert_eq!(lop, crate::BinOp::Mul);
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn left_associative_same_precedence() {
        let (ast, diags) = parse_str("a - b - c;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Sub);
        let (lop, llhs, lrhs) = binary(ast.try_expr(lhs).unwrap());
        assert_eq!(lop, crate::BinOp::Sub);
        assert!(matches!(
            ast.try_expr(llhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(matches!(
            ast.try_expr(lrhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn equality_inside_logical() {
        let (ast, diags) = parse_str("a === b && c === d;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::And);
        let (lop, ..) = binary(ast.try_expr(lhs).unwrap());
        assert_eq!(lop, crate::BinOp::Eq);
        let (rop, ..) = binary(ast.try_expr(rhs).unwrap());
        assert_eq!(rop, crate::BinOp::Eq);
    }

    #[test]
    fn double_equal_is_same_variant_as_triple() {
        let (ast, _) = parse_str("a == b;");
        let outer = expr_of_single_stmt(&ast);
        let (op, ..) = binary(outer);
        assert_eq!(op, crate::BinOp::Eq);
    }

    #[test]
    fn bang_eq_is_not_eq() {
        let (ast, _) = parse_str("a != b;");
        let outer = expr_of_single_stmt(&ast);
        let (op, ..) = binary(outer);
        assert_eq!(op, crate::BinOp::NotEq);
    }

    #[test]
    fn comparison_has_higher_prec_than_logical() {
        let (ast, _) = parse_str("a < b && c;");
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, _) = binary(outer);
        assert_eq!(op, crate::BinOp::And);
        let (lop, ..) = binary(ast.try_expr(lhs).unwrap());
        assert_eq!(lop, crate::BinOp::Lt);
    }

    #[test]
    fn full_precedence_chain_snapshot() {
        let (ast, diags) = parse_str("a || b && c === d < e + f * g;");
        assert!(diags.is_empty());
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn paren_overrides_precedence() {
        let (ast, _) = parse_str("(a + b) * c;");
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Mul);
        let crate::ExprKind::Paren(inner_id) = ast.try_expr(lhs).unwrap().kind else {
            panic!("expected Paren on lhs");
        };
        let (inner_op, ..) = binary(ast.try_expr(inner_id).unwrap());
        assert_eq!(inner_op, crate::BinOp::Add);
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn binary_missing_rhs_diagnoses() {
        let (ast, diags) = parse_str("a +;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Expression expected.");
        assert!(ast.top_level.is_empty());
    }

    fn unary(e: &crate::Expr) -> (crate::UnOp, crate::ExprId) {
        match e.kind {
            crate::ExprKind::Unary { op, operand } => (op, operand),
            _ => panic!("expected Unary, got {:?}", e.kind),
        }
    }

    #[test]
    fn parse_unary_not() {
        let (ast, _) = parse_str("!x;");
        let outer = expr_of_single_stmt(&ast);
        let (op, operand) = unary(outer);
        assert_eq!(op, crate::UnOp::Not);
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(outer.span, crate::Span::new(F, 0, 2).unwrap());
    }

    #[test]
    fn parse_unary_neg() {
        let (ast, _) = parse_str("-x;");
        let (op, _) = unary(expr_of_single_stmt(&ast));
        assert_eq!(op, crate::UnOp::Neg);
    }

    #[test]
    fn parse_unary_pos() {
        let (ast, _) = parse_str("+x;");
        let (op, _) = unary(expr_of_single_stmt(&ast));
        assert_eq!(op, crate::UnOp::Pos);
    }

    #[test]
    fn repeated_unary_not() {
        let (ast, _) = parse_str("!!x;");
        let outer = expr_of_single_stmt(&ast);
        let (op, operand) = unary(outer);
        assert_eq!(op, crate::UnOp::Not);
        let (inner_op, inner_operand) = unary(ast.try_expr(operand).unwrap());
        assert_eq!(inner_op, crate::UnOp::Not);
        assert!(matches!(
            ast.try_expr(inner_operand).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn unary_binds_tighter_than_binary() {
        let (ast, _) = parse_str("-x + 1;");
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Add);
        let (unop, _) = unary(ast.try_expr(lhs).unwrap());
        assert_eq!(unop, crate::UnOp::Neg);
        assert_eq!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
    }

    #[test]
    fn unary_over_paren() {
        let (ast, _) = parse_str("-(x + 1);");
        let outer = expr_of_single_stmt(&ast);
        let (op, operand) = unary(outer);
        assert_eq!(op, crate::UnOp::Neg);
        let crate::ExprKind::Paren(inner_id) = ast.try_expr(operand).unwrap().kind else {
            panic!("expected Paren");
        };
        let (inner_op, ..) = binary(ast.try_expr(inner_id).unwrap());
        assert_eq!(inner_op, crate::BinOp::Add);
    }

    #[test]
    fn parse_is_as_expression_rejected() {
        let (_, diags) = parse_str("x is number;");
        assert!(!diags.is_empty(), "expected parse error for `x is T`");
    }

    fn as_cast(e: &crate::Expr) -> (crate::ExprId, &crate::TypeAnnotation) {
        match &e.kind {
            crate::ExprKind::As { expr, ty } => (*expr, ty),
            other => panic!("expected ExprKind::As, got {other:?}"),
        }
    }

    #[test]
    fn parse_instanceof_class() {
        let (ast, diags) = parse_str("x instanceof Foo;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let crate::ExprKind::InstanceOf { value, ty } = &outer.kind else {
            panic!("expected ExprKind::InstanceOf, got {:?}", outer.kind);
        };
        assert!(matches!(
            ast.try_expr(*value).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Name { .. }));
    }

    #[test]
    fn parse_instanceof_binds_tighter_than_logical_and() {
        // `a instanceof B && c` parses as `(a instanceof B) && c`.
        let (ast, diags) = parse_str("a instanceof B && c;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::And);
        assert!(matches!(
            ast.try_expr(lhs).unwrap().kind,
            crate::ExprKind::InstanceOf { .. }
        ));
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    /// `<T>x` produces the same node as `x as T`, so everything downstream of the
    /// parser sees one construct rather than two.
    #[test]
    fn parse_angle_cast_lowers_to_the_as_node() {
        let (ast, diags) = parse_str("<number>x;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (inner, ty) = as_cast(outer);
        assert!(matches!(
            ast.try_expr(inner).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Name { .. }));
    }

    /// A `<` that means comparison always has a left operand, so it never reaches
    /// the cast branch. This is the regression the cast syntax could most easily
    /// have caused.
    #[test]
    fn a_less_than_comparison_is_not_read_as_a_cast() {
        let (ast, diags) = parse_str("a < b;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let e = expr_of_single_stmt(&ast);
        assert!(matches!(e.kind, crate::ExprKind::Binary { .. }));
    }

    #[test]
    fn parse_typeof_in_type_position() {
        let (_ast, diags) = parse_str("let a: typeof b = 1;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn parse_typeof_with_a_dotted_path() {
        let (_ast, diags) = parse_str("let a: typeof b.c.d = 1;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn parse_as_primitive() {
        let (ast, diags) = parse_str("x as number;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (inner, ty) = as_cast(outer);
        assert!(matches!(
            ast.try_expr(inner).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        match &ty.kind {
            crate::TypeAnnotationKind::Name { args, .. } => {
                assert!(args.is_empty());
            }
            other => panic!("expected Name target, got {other:?}"),
        }
        assert_eq!(outer.span, crate::Span::new(F, 0, 11).unwrap());
    }

    #[test]
    fn parse_as_object_literal_type() {
        let (ast, diags) = parse_str("x as { a: number };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (_, ty) = as_cast(outer);
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Object { .. }));
    }

    #[test]
    fn parse_as_array_short() {
        let (ast, diags) = parse_str("x as string[];");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (_, ty) = as_cast(outer);
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Array { .. }));
    }

    #[test]
    fn parse_as_array_generic() {
        let (ast, diags) = parse_str("x as T[];");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (_, ty) = as_cast(outer);
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Array { .. }));
    }

    #[test]
    fn parse_as_generic_instantiation() {
        let (ast, diags) = parse_str("x as Foo<Bar>;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (_, ty) = as_cast(outer);
        match &ty.kind {
            crate::TypeAnnotationKind::Name { args, .. } => {
                assert_eq!(args.len(), 1, "Foo<Bar> has one type arg");
            }
            other => panic!("expected Name with type args, got {other:?}"),
        }
    }

    #[test]
    fn parse_as_precedence_higher_than_additive() {
        let (ast, diags) = parse_str("x as number + 1;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Add);
        assert!(matches!(
            ast.try_expr(lhs).unwrap().kind,
            crate::ExprKind::As { .. }
        ));
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Number(_)
        ));
    }

    #[test]
    fn parse_as_precedence_lower_than_unary() {
        let (ast, diags) = parse_str("!x as boolean;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (inner, _) = as_cast(outer);
        assert!(matches!(
            ast.try_expr(inner).unwrap().kind,
            crate::ExprKind::Unary {
                op: crate::UnOp::Not,
                ..
            }
        ));
    }

    #[test]
    fn parse_as_left_associative_chain() {
        let (ast, diags) = parse_str("x as A as B;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (inner, _outer_ty) = as_cast(outer);
        let (innermost, _inner_ty) = as_cast(ast.try_expr(inner).unwrap());
        assert!(matches!(
            ast.try_expr(innermost).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn parse_as_inside_call_arg() {
        let (ast, diags) = parse_str("f(x as T);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        match &outer.kind {
            crate::ExprKind::Call { args, .. } => {
                assert_eq!(args.len(), 1);
                assert!(matches!(
                    ast.try_expr(args[0]).unwrap().kind,
                    crate::ExprKind::As { .. }
                ));
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    #[test]
    fn parse_as_after_field_access() {
        let (ast, diags) = parse_str("obj.field as T;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (inner, _) = as_cast(outer);
        assert!(matches!(
            ast.try_expr(inner).unwrap().kind,
            crate::ExprKind::FieldAccess { .. }
        ));
    }

    #[test]
    fn parse_type_guard_return_annotation_on_function() {
        let src = "function isCircle(s: Shape): s is Circle { return true; }";
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function {
                ref return_type,
                ref type_predicate,
                ..
            } => {
                assert!(
                    return_type.is_none(),
                    "predicate form leaves return_type empty",
                );
                let tp = type_predicate.as_ref().expect("predicate parsed");
                assert_eq!(tp.param.name, "s");
                assert!(!tp.asserts);
                assert!(matches!(
                    tp.asserted.as_ref().map(|a| &a.kind),
                    Some(crate::TypeAnnotationKind::Name { .. })
                ));
                assert_eq!(tp.span, crate::Span::new(F, 29, 40).unwrap());
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_type_guard_return_annotation_on_arrow() {
        let src = "const f = (s: Shape): s is Circle => true;";
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let value = match &ast.try_stmt(ast.top_level[0]).unwrap().kind {
            crate::StmtKind::Const { value, .. } => *value,
            _ => panic!("expected const"),
        };
        match &ast.try_expr(value).unwrap().kind {
            crate::ExprKind::Arrow {
                return_type,
                type_predicate,
                ..
            } => {
                assert!(return_type.is_none());
                let tp = type_predicate.as_ref().expect("predicate parsed");
                assert_eq!(tp.param.name, "s");
            }
            other => panic!("expected Arrow, got {other:?}"),
        }
    }

    #[test]
    fn parse_plain_return_type_unaffected_by_predicate_parser() {
        let src = "function f(s: Shape): boolean { return true; }";
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function {
                ref return_type,
                ref type_predicate,
                ..
            } => {
                assert!(return_type.is_some(), "plain form has return_type");
                assert!(type_predicate.is_none(), "plain form has no type_predicate",);
            }
            _ => panic!("expected Function"),
        }
    }

    /// The predicate a single function declaration or `const f = (…) => …`
    /// declares.
    fn parsed_predicate(src: &str) -> crate::TypePredicateAnnotation {
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        match &single_stmt(&ast).kind {
            crate::StmtKind::Function {
                return_type,
                type_predicate,
                ..
            } => {
                assert!(return_type.is_none());
                type_predicate.clone().expect("predicate parsed")
            }
            crate::StmtKind::Const { value, .. } => match &ast.try_expr(*value).unwrap().kind {
                crate::ExprKind::Arrow {
                    return_type,
                    type_predicate,
                    ..
                } => {
                    assert!(return_type.is_none());
                    type_predicate.clone().expect("predicate parsed")
                }
                other => panic!("expected Arrow, got {other:?}"),
            },
            other => panic!("expected Function or const, got {other:?}"),
        }
    }

    #[test]
    fn parse_assertion_return_annotations() {
        let tp = parsed_predicate("function f(x: unknown): asserts x is string {}");
        assert!(tp.asserts);
        assert_eq!(tp.param.name, "x");
        assert!(tp.asserted.is_some());
        assert_eq!(tp.span, crate::Span::new(F, 24, 43).unwrap());

        let tp = parsed_predicate("function f(x: unknown): asserts x {}");
        assert!(tp.asserts);
        assert!(tp.asserted.is_none());
        assert_eq!(tp.span, crate::Span::new(F, 24, 33).unwrap());

        let tp = parsed_predicate("const f = (x: unknown): asserts x is string => {};");
        assert!(tp.asserts && tp.asserted.is_some());
        let tp = parsed_predicate("const f = (x: unknown): asserts x => {};");
        assert!(tp.asserts && tp.asserted.is_none());
    }

    #[test]
    fn parse_asserts_as_a_name() {
        // A guard on a parameter named `asserts`.
        let tp =
            parsed_predicate("function f(asserts: unknown): asserts is string { return true; }");
        assert!(!tp.asserts);
        assert_eq!(tp.param.name, "asserts");
        // A type named `asserts`.
        for src in [
            "function f(x: unknown): asserts { return x; }",
            "const f = (x: unknown): asserts => x;",
        ] {
            let (ast, diags) = parse_str(src);
            assert!(
                diags.is_empty(),
                "unexpected diagnostics for {src}: {diags:?}"
            );
            let has_predicate = match &single_stmt(&ast).kind {
                crate::StmtKind::Function { type_predicate, .. } => type_predicate.is_some(),
                crate::StmtKind::Const { value, .. } => matches!(
                    &ast.try_expr(*value).unwrap().kind,
                    crate::ExprKind::Arrow {
                        type_predicate: Some(_),
                        ..
                    }
                ),
                _ => true,
            };
            assert!(!has_predicate, "{src} has no predicate");
        }
    }

    #[test]
    fn parse_type_guard_rejects_non_return_position() {
        let (_, diags) = parse_str("let x: y is Foo = null;");
        assert!(
            !diags.is_empty(),
            "expected parse error for `is` outside return-type position",
        );
    }

    #[test]
    fn parse_typeof_prefix() {
        let (ast, diags) = parse_str("typeof x;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let crate::ExprKind::Typeof { operand } = outer.kind else {
            panic!("expected Typeof, got {:?}", outer.kind);
        };
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(outer.span, crate::Span::new(F, 0, 8).unwrap());
    }

    #[test]
    fn parse_typeof_in_equality() {
        let (ast, diags) = parse_str(r#"typeof x === "number";"#);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Eq);
        assert!(matches!(
            ast.try_expr(lhs).unwrap().kind,
            crate::ExprKind::Typeof { .. }
        ));
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::String(ref s) if s == "number"
        ));
    }

    #[test]
    fn parse_let_without_type() {
        let (ast, diags) = parse_str("let x = 1;");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        assert_eq!(stmt.span, crate::Span::new(F, 0, 10).unwrap());
        match stmt.kind {
            crate::StmtKind::Let {
                ref name,
                ref ty,
                value,
                ..
            } => {
                assert_eq!(name.name, "x");
                assert_eq!(name.span, crate::Span::new(F, 4, 5).unwrap());
                assert!(ty.is_none());
                assert_eq!(
                    ast.try_expr(value).unwrap().kind,
                    crate::ExprKind::Number(1.0)
                );
            }
            _ => panic!("expected Let"),
        }
    }

    #[test]
    fn parse_const_with_type_and_string() {
        let (ast, diags) = parse_str(r#"const y: string = "hi";"#);
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Const {
                ref name,
                ref ty,
                value,
                ..
            } => {
                assert_eq!(name.name, "y");
                assert_eq!(name.span, crate::Span::new(F, 6, 7).unwrap());
                let ty = ty.as_ref().expect("expected type annotation");
                assert!(matches!(ty.kind, crate::TypeAnnotationKind::Name { .. }));
                assert_eq!(ty.span, crate::Span::new(F, 9, 15).unwrap());
                assert_eq!(
                    ast.try_expr(value).unwrap().kind,
                    crate::ExprKind::String("hi".to_string())
                );
            }
            _ => panic!("expected Const"),
        }
    }

    #[test]
    fn parse_let_with_type_and_binary_initializer() {
        let (ast, diags) = parse_str("let z: number = 1 + 2;");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Let { ref ty, value, .. } => {
                assert!(ty.is_some());
                let (op, ..) = binary(ast.try_expr(value).unwrap());
                assert_eq!(op, crate::BinOp::Add);
            }
            _ => panic!("expected Let"),
        }
    }

    #[test]
    fn void_type_annotation_is_accepted_syntactically() {
        let (ast, diags) = parse_str("let v: void = null;");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Let { ref ty, .. } => {
                let ty = ty.as_ref().unwrap();
                assert!(matches!(ty.kind, crate::TypeAnnotationKind::Name { .. }));
                assert_eq!(ty.span, crate::Span::new(F, 7, 11).unwrap());
            }
            _ => panic!("expected Let"),
        }
    }

    #[test]
    fn const_missing_initializer_diagnoses() {
        let (ast, diags) = parse_str("const x;");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "'const' declarations must be initialized."
        );
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn parse_const_object_shorthand_pattern() {
        let (ast, diags) = parse_str("const { a, b } = obj;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::ConstPattern {
                binding:
                    crate::Binding::Object {
                        ref fields,
                        ref rest,
                        ..
                    },
                ..
            } => {
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].source.name, "a");
                assert_eq!(fields[0].local.name, "a");
                assert_eq!(fields[1].source.name, "b");
                assert_eq!(fields[1].local.name, "b");
                assert!(rest.is_none());
            }
            _ => panic!("expected ConstPattern Object, got {:?}", stmt.kind),
        }
    }

    #[test]
    fn parse_const_object_pattern_keyword_source_key() {
        let (ast, diags) = parse_str("const { type: statusType, default: fallback } = obj;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::ConstPattern {
            binding: crate::Binding::Object { ref fields, .. },
            ..
        } = stmt.kind
        else {
            panic!("expected object const pattern");
        };

        let names: Vec<(&str, &str)> = fields
            .iter()
            .map(|f| (f.source.name.as_str(), f.local.name.as_str()))
            .collect();
        assert_eq!(names, vec![("type", "statusType"), ("default", "fallback")]);
    }

    #[test]
    fn parse_const_object_pattern_keyword_shorthand_rejected() {
        let (_ast, diags) = parse_str("const { default } = obj;");
        assert!(
            diags.iter().any(|d| d.message == "':' expected."),
            "expected keyword-shorthand diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn parse_const_object_renamed_pattern() {
        let (ast, diags) = parse_str("const { a: x, b: y } = obj;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::ConstPattern {
                binding: crate::Binding::Object { ref fields, .. },
                ..
            } => {
                assert_eq!(fields[0].source.name, "a");
                assert_eq!(fields[0].local.name, "x");
                assert_eq!(fields[1].source.name, "b");
                assert_eq!(fields[1].local.name, "y");
            }
            ref other => panic!("expected ConstPattern Object, got {other:?}"),
        }
    }

    #[test]
    fn parse_const_object_with_rest() {
        let (ast, diags) = parse_str("const { a, ...rest } = obj;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::ConstPattern {
                binding:
                    crate::Binding::Object {
                        ref fields,
                        ref rest,
                        ..
                    },
                ..
            } => {
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].source.name, "a");
                let r = rest.as_ref().expect("expected rest");
                assert_eq!(r.name, "rest");
            }
            ref other => panic!("expected ConstPattern Object, got {other:?}"),
        }
    }

    #[test]
    fn parse_const_array_pattern() {
        let (ast, diags) = parse_str("const [x, y] = arr;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::ConstPattern {
                binding:
                    crate::Binding::Array {
                        ref elems,
                        ref rest,
                        ..
                    },
                ..
            } => {
                assert_eq!(elems.len(), 2);
                assert_eq!(elems[0].as_ref().unwrap().name, "x");
                assert_eq!(elems[1].as_ref().unwrap().name, "y");
                assert!(rest.is_none());
            }
            ref other => panic!("expected ConstPattern Array, got {other:?}"),
        }
    }

    #[test]
    fn parse_const_array_with_hole_and_rest() {
        let (ast, diags) = parse_str("const [, x, ...rest] = arr;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::ConstPattern {
                binding:
                    crate::Binding::Array {
                        ref elems,
                        ref rest,
                        ..
                    },
                ..
            } => {
                assert_eq!(elems.len(), 2);
                assert!(elems[0].is_none(), "first slot should be a hole");
                assert_eq!(elems[1].as_ref().unwrap().name, "x");
                assert_eq!(rest.as_ref().unwrap().name, "rest");
            }
            ref other => panic!("expected ConstPattern Array, got {other:?}"),
        }
    }

    #[test]
    fn parse_let_object_pattern() {
        let (ast, diags) = parse_str("let { a, b } = obj;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        assert!(matches!(
            single_stmt(&ast).kind,
            crate::StmtKind::LetPattern {
                binding: crate::Binding::Object { .. },
                ..
            }
        ));
    }

    #[test]
    fn parse_function_param_object_pattern() {
        let src = "function f({ a, b }: T): void { return; }";
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::Function { ref params, .. } => {
                assert_eq!(params.len(), 1);
                let p = &params[0];
                assert!(p.pattern.is_some(), "expected pattern param");
                assert_eq!(p.name.name, "", "pattern placeholder uses empty name");
                match p.pattern.as_ref().unwrap() {
                    crate::Binding::Object { fields, .. } => {
                        assert_eq!(fields.len(), 2);
                        assert_eq!(fields[0].source.name, "a");
                    }
                    other => panic!("expected Object binding, got {other:?}"),
                }
            }
            ref other => panic!("expected Function, got {other:?}"),
        }
    }

    #[test]
    fn parse_arrow_param_array_pattern() {
        let src = "const g = ([x, y]: number[]): number => x + y;";
        let (_ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected: {diags:?}");
    }

    #[test]
    fn parse_destructure_nested_rejected() {
        let (_ast, diags) = parse_str("const { a: { b } } = obj;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("nested destructuring")),
            "expected nested-destructuring diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_destructure_array_nested_rejected() {
        let (_ast, diags) = parse_str("const [[a]] = arr;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("nested destructuring")),
            "expected nested-destructuring diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_destructure_pattern_defaults() {
        let (ast, diags) = parse_str("const { a = 1, b: c = 2 } = obj;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::ConstPattern { ref binding, .. } = single_stmt(&ast).kind else {
            panic!("expected pattern")
        };
        let crate::Binding::Object { fields, .. } = binding else {
            panic!("expected object")
        };
        assert_eq!(fields.len(), 2);
        assert!(fields.iter().all(|field| field.default.is_some()));
        assert_eq!(fields[1].local.name, "c");
    }

    #[test]
    fn parse_destructure_param_default() {
        let (ast, diags) = parse_str("function f({ a = 1 }: T = obj): void { return; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Function { ref params, .. } = single_stmt(&ast).kind else {
            panic!("expected function")
        };
        assert!(params[0].default.is_some());
        assert!(params[0].pattern.is_some());
    }

    #[test]
    fn parse_destructure_rest_not_last_rejected() {
        let (_ast, diags) = parse_str("const { ...rest, a } = obj;");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("A rest element must be last in a destructuring pattern.")),
            "expected rest-not-last diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_destructure_empty_object_rejected() {
        let (_ast, diags) = parse_str("const { } = obj;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("empty object destructuring pattern")),
            "expected empty-pattern diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_ternary_simple() {
        let (ast, diags) = parse_str("const x: number = a ? 1 : 2;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const, got {:?}", stmt.kind);
        };
        assert!(matches!(
            ast.try_expr(value).unwrap().kind,
            crate::ExprKind::Ternary { .. }
        ));
    }

    #[test]
    fn parse_ternary_nested_right_assoc() {
        let (ast, diags) = parse_str("const x: number = a ? 1 : b ? 2 : 3;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Ternary { else_, .. } = ast.try_expr(value).unwrap().kind else {
            panic!("expected outer Ternary");
        };
        assert!(matches!(
            ast.try_expr(else_).unwrap().kind,
            crate::ExprKind::Ternary { .. }
        ));
    }

    #[test]
    fn parse_ternary_missing_colon_diagnoses() {
        let (_, diags) = parse_str("const x: number = a ? 1;");
        assert!(
            diags.iter().any(|d| d.message.contains("':' expected.")),
            "expected colon diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_nullish_coalesce_binop() {
        let (ast, diags) = parse_str("const x: number = a ?? 1;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        match ast.try_expr(value).unwrap().kind {
            crate::ExprKind::Binary { op, .. } => {
                assert_eq!(op, crate::BinOp::NullishCoalesce);
            }
            ref other => panic!("expected Binary NullishCoalesce, got {other:?}"),
        }
    }

    #[test]
    fn parse_nullish_left_associative() {
        let (ast, diags) = parse_str("const x: number = a ?? b ?? c;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Binary { lhs, .. } = ast.try_expr(value).unwrap().kind else {
            panic!("expected outer Binary");
        };
        match ast.try_expr(lhs).unwrap().kind {
            crate::ExprKind::Binary { op, .. } => {
                assert_eq!(op, crate::BinOp::NullishCoalesce);
            }
            ref other => panic!("expected inner Binary, got {other:?}"),
        }
    }

    #[test]
    fn parse_pow_is_right_associative() {
        let (ast, diags) = parse_str("const x: number = 2 ** 3 ** 2;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Binary { op, rhs, .. } = ast.try_expr(value).unwrap().kind else {
            panic!("expected outer Binary");
        };
        assert_eq!(op, crate::BinOp::Pow);
        match ast.try_expr(rhs).unwrap().kind {
            crate::ExprKind::Binary { op: inner_op, .. } => {
                assert_eq!(inner_op, crate::BinOp::Pow);
            }
            ref other => panic!("expected inner Pow Binary on RHS, got {other:?}"),
        }
    }

    #[test]
    fn parse_pow_higher_than_multiply() {
        let (ast, diags) = parse_str("const x: number = 2 * 3 ** 2;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Binary { op, rhs, .. } = ast.try_expr(value).unwrap().kind else {
            panic!("expected outer Binary");
        };
        assert_eq!(op, crate::BinOp::Mul);
        match ast.try_expr(rhs).unwrap().kind {
            crate::ExprKind::Binary { op: inner_op, .. } => {
                assert_eq!(inner_op, crate::BinOp::Pow);
            }
            ref other => panic!("expected Pow on the RHS of *, got {other:?}"),
        }
    }

    #[test]
    fn parse_compound_assign_ident() {
        let (ast, diags) = parse_str("function main(): void { let x: number = 0; x += 5; }");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let func = ast.top_level.iter().find_map(|sid| {
            if let crate::StmtKind::Function { body, .. } = &ast.try_stmt(*sid).unwrap().kind {
                Some(*body)
            } else {
                None
            }
        });
        let crate::StmtKind::Block(stmts) = &ast.try_stmt(func.expect("main")).unwrap().kind else {
            panic!("expected function body to be a block");
        };
        let target = stmts
            .iter()
            .find_map(|sid| match &ast.try_stmt(*sid).unwrap().kind {
                crate::StmtKind::CompoundAssign { target, op, .. } => {
                    Some((target.name.clone(), *op))
                }
                _ => None,
            });
        let (name, op) = target.expect("expected a CompoundAssign in the body");
        assert_eq!(name, "x");
        assert_eq!(op, crate::BinOp::Add);
    }

    #[test]
    fn parse_nullish_mixed_with_or_rejected() {
        let (_, diags) = parse_str("const x: number = a || b ?? c;");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("'||' and '??' operations cannot be mixed without parentheses.")),
            "expected mixing diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_nullish_mixed_with_and_rejected() {
        let (_, diags) = parse_str("const x: number = a && b ?? c;");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("'&&' and '??' operations cannot be mixed without parentheses.")),
            "expected mixing diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_nullish_followed_by_logical_rejected() {
        for (source, help) in [
            (
                "const x: number = a ?? b || c;",
                "`(a ?? b) || c` or `a ?? (b || c)`",
            ),
            (
                "const x: number = a ?? b && c;",
                "`(a ?? b) && c` or `a ?? (b && c)`",
            ),
            (
                "const x: number = a ?? b ?? c || d;",
                "`(a ?? b) || c` or `a ?? (b || c)`",
            ),
            // One error per chain, however many mixes it has.
            (
                "const x: number = a || b ?? c || d;",
                "`(a || b) ?? c` or `a || (b ?? c)`",
            ),
        ] {
            let (_, diags) = parse_str(source);
            assert_eq!(diags.len(), 1, "diags for {source:?}: {diags:?}");
            assert!(
                diags[0]
                    .message
                    .ends_with("operations cannot be mixed without parentheses."),
                "message for {source:?}: {diags:?}",
            );
            assert!(
                diags[0].help.iter().any(|h| h.contains(help)),
                "help for {source:?}: {diags:?}",
            );
        }
    }

    #[test]
    fn parse_nullish_operand_keeps_tighter_operators() {
        // `a ?? (b == c)`: only `||` and `&&` are excluded from a `??` operand.
        let (ast, diags) = parse_str("const x: boolean = a ?? b == c;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Binary { op, rhs, .. } = ast.try_expr(value).unwrap().kind else {
            panic!("expected outer Binary");
        };
        assert_eq!(op, crate::BinOp::NullishCoalesce);
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Binary {
                op: crate::BinOp::Eq,
                ..
            }
        ));
    }

    #[test]
    fn parse_nullish_with_parens_ok() {
        let (_, diags) = parse_str("const x: number = (a || b) ?? c;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
    }

    #[test]
    fn parse_optional_field_chain() {
        let (ast, diags) = parse_str("const x: number = a?.b;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        match ast.try_expr(value).unwrap().kind {
            crate::ExprKind::OptionalChain { ref parts, .. } => {
                assert_eq!(parts.len(), 1);
                match &parts[0] {
                    crate::ChainPart::Field { name, optional, .. } => {
                        assert_eq!(name.name, "b");
                        assert!(*optional);
                    }
                    other => panic!("expected Field, got {other:?}"),
                }
            }
            ref other => panic!("expected OptionalChain, got {other:?}"),
        }
    }

    #[test]
    fn parse_optional_chain_continues_after_first_dot() {
        let (ast, diags) = parse_str("const x: number = a?.b.c;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        match ast.try_expr(value).unwrap().kind {
            crate::ExprKind::OptionalChain { ref parts, .. } => {
                assert_eq!(parts.len(), 2);
                if let crate::ChainPart::Field { optional, .. } = &parts[0] {
                    assert!(*optional);
                }
                if let crate::ChainPart::Field { optional, .. } = &parts[1] {
                    assert!(!*optional);
                }
            }
            ref other => panic!("expected OptionalChain, got {other:?}"),
        }
    }

    #[test]
    fn parse_optional_chain_multiple_short_circuits() {
        let (ast, diags) = parse_str("const x: number = a?.b?.c;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::OptionalChain { parts, .. } = &ast.try_expr(value).unwrap().kind
        else {
            panic!("expected OptionalChain");
        };
        assert_eq!(parts.len(), 2);
        for p in parts {
            if let crate::ChainPart::Field { optional, .. } = p {
                assert!(*optional, "both parts should be optional");
            }
        }
    }

    #[test]
    fn parse_optional_call_and_index() {
        let (_, diags) = parse_str("const x: number = f?.();");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let (_, diags) = parse_str("const y: number = arr?.[0];");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
    }

    #[test]
    fn parse_optional_chain_terminates_at_questionmark_for_ternary() {
        let (ast, diags) = parse_str("const x: number = a?.b ? c : d;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Ternary { cond, .. } = ast.try_expr(value).unwrap().kind else {
            panic!(
                "expected top-level Ternary, got {:?}",
                ast.try_expr(value).unwrap().kind
            );
        };
        assert!(matches!(
            ast.try_expr(cond).unwrap().kind,
            crate::ExprKind::OptionalChain { .. }
        ));
    }

    #[test]
    fn parse_nullish_below_ternary() {
        let (ast, diags) = parse_str("const x: number = a ?? b ? c : d;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Const { value, .. } = stmt.kind else {
            panic!("expected Const");
        };
        let crate::ExprKind::Ternary { cond, .. } = ast.try_expr(value).unwrap().kind else {
            panic!("expected top-level Ternary");
        };
        match ast.try_expr(cond).unwrap().kind {
            crate::ExprKind::Binary { op, .. } => {
                assert_eq!(op, crate::BinOp::NullishCoalesce);
            }
            ref other => panic!("expected Binary ??, got {other:?}"),
        }
    }

    #[test]
    fn let_missing_initializer_starts_undefined() {
        let (ast, diags) = parse_str("let x;");
        assert!(diags.is_empty());
        assert_eq!(ast.implicit_initializers.len(), 1);
        assert_eq!(ast.top_level.len(), 1);
    }

    #[test]
    fn missing_identifier_after_let_diagnoses() {
        let (ast, diags) = parse_str("let = 1;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Variable declaration expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn missing_type_after_colon_diagnoses() {
        let (ast, diags) = parse_str("let x: = 1;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Type expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn missing_semicolon_after_declaration_diagnoses() {
        let (ast, diags) = parse_str("let x = 1 y;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "';' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn expression_statements_still_parse() {
        let (ast, diags) = parse_str("42;");
        assert!(diags.is_empty());
        assert_eq!(ast.top_level.len(), 1);
    }

    #[test]
    fn snapshot_mixed_declarations() {
        let (ast, diags) =
            parse_str(r#"let x = 1; const y: string = "hi"; let z: number = 1 + 2;"#);
        assert!(diags.is_empty());
        assert_eq!(ast.top_level.len(), 3);
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn parse_function_typical() {
        let (ast, diags) = parse_str("function f(a: number, b: string): boolean { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function {
                ref name,
                ref generics,
                ref params,
                ref return_type,
                body,
                ..
            } => {
                assert_eq!(name.name, "f");
                assert_eq!(name.span, crate::Span::new(F, 9, 10).unwrap());
                assert!(generics.is_empty());
                assert_eq!(params.len(), 2);
                assert_eq!(params[0].name.name, "a");
                assert_eq!(params[0].name.span, crate::Span::new(F, 11, 12).unwrap());
                let p0_ty = params[0]
                    .ty
                    .as_ref()
                    .expect("function-decl param requires annotation");
                assert!(matches!(p0_ty.kind, crate::TypeAnnotationKind::Name { .. }));
                assert_eq!(p0_ty.span, crate::Span::new(F, 14, 20).unwrap()); // `number`
                assert_eq!(params[1].name.name, "b");
                assert_eq!(params[1].name.span, crate::Span::new(F, 22, 23).unwrap());
                let p1_ty = params[1]
                    .ty
                    .as_ref()
                    .expect("function-decl param requires annotation");
                assert_eq!(p1_ty.span, crate::Span::new(F, 25, 31).unwrap()); // `string`
                let return_type = return_type.as_ref().expect("plain return type");
                assert!(matches!(
                    return_type.kind,
                    crate::TypeAnnotationKind::Name { .. }
                ));
                assert_eq!(return_type.span, crate::Span::new(F, 34, 41).unwrap()); // `boolean`
                let block = ast.try_stmt(body).unwrap();
                assert!(matches!(block.kind, crate::StmtKind::Block(ref v) if v.is_empty()));
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_function_with_doc_comment() {
        let (ast, diags) = parse_str(
            "/**\n * Sum two numbers.\n * @param a First.\n * @param b Second.\n */\nfunction add(a: number, b: number): number { return a + b; }",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::Function { doc, .. } => {
                let d = doc.as_ref().expect("doc attached");
                assert_eq!(d.summary, "Sum two numbers.");
                assert_eq!(d.params.len(), 2);
                assert_eq!(d.params[0].name, "a");
                assert_eq!(d.params[1].name, "b");
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_interface_member_docs() {
        let (ast, diags) = parse_str(
            "interface Foo {\n  /** First method. */ first(): void;\n  /** A field. */ field: number;\n}",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::InterfaceDecl { members, .. } => {
                assert_eq!(members.len(), 2);
                match &members[0] {
                    crate::InterfaceMember::Method { doc, .. } => {
                        assert_eq!(doc.as_ref().unwrap().summary, "First method.");
                    }
                    _ => panic!("expected Method first"),
                }
                match &members[1] {
                    crate::InterfaceMember::Property { doc, .. } => {
                        assert_eq!(doc.as_ref().unwrap().summary, "A field.");
                    }
                    _ => panic!("expected Property second"),
                }
            }
            _ => panic!("expected InterfaceDecl"),
        }
    }

    #[test]
    fn parse_numeric_enum_all_implicit() {
        let (ast, diags) = parse_str("enum Direction { Up, Down, Left, Right }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::EnumDecl { name, members, doc } => {
                assert_eq!(name.name, "Direction");
                assert!(doc.is_none());
                assert_eq!(members.len(), 4);
                for (m, expected) in members.iter().zip(["Up", "Down", "Left", "Right"]) {
                    assert_eq!(m.name.name, expected);
                    assert!(m.value.is_none(), "expected no initializer on {expected}");
                }
            }
            _ => panic!("expected EnumDecl"),
        }
    }

    #[test]
    fn parse_string_enum_all_explicit() {
        let (ast, diags) =
            parse_str("enum Status { Active = \"active\", Inactive = \"inactive\" }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::EnumDecl { name, members, .. } => {
                assert_eq!(name.name, "Status");
                assert_eq!(members.len(), 2);
                match &members[0].value {
                    Some(crate::EnumInitializer::String { value, .. }) => {
                        assert_eq!(value, "active");
                    }
                    other => panic!("expected String init, got {other:?}"),
                }
                match &members[1].value {
                    Some(crate::EnumInitializer::String { value, .. }) => {
                        assert_eq!(value, "inactive");
                    }
                    other => panic!("expected String init, got {other:?}"),
                }
            }
            _ => panic!("expected EnumDecl"),
        }
    }

    #[test]
    fn parse_numeric_enum_with_negative_init() {
        let (ast, diags) = parse_str("enum D { Up = 1, Down = -1 }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::EnumDecl { members, .. } => {
                assert_eq!(members.len(), 2);
                match &members[0].value {
                    Some(crate::EnumInitializer::Number { value, .. }) => {
                        assert_eq!(*value, 1.0);
                    }
                    other => panic!("expected Number init, got {other:?}"),
                }
                match &members[1].value {
                    Some(crate::EnumInitializer::Number { value, .. }) => {
                        assert_eq!(*value, -1.0);
                    }
                    other => panic!("expected Number init, got {other:?}"),
                }
            }
            _ => panic!("expected EnumDecl"),
        }
    }

    #[test]
    fn parse_enum_mixed_kinds_is_parse_error() {
        let (_ast, diags) = parse_str("enum Mix { A = 1, B = \"two\" }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("mixed numeric and string")),
            "expected mixed-kind diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn parse_enum_member_docs() {
        let (ast, diags) = parse_str(
            "enum D {\n  /** The first one. */ A = 1,\n  /** The second one. */ B = 2,\n}",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::EnumDecl { members, .. } => {
                assert_eq!(members.len(), 2);
                assert_eq!(
                    members[0].doc.as_ref().expect("first doc").summary,
                    "The first one."
                );
                assert_eq!(
                    members[1].doc.as_ref().expect("second doc").summary,
                    "The second one."
                );
            }
            _ => panic!("expected EnumDecl"),
        }
    }

    #[test]
    fn parse_enum_trailing_comma_ok() {
        let (ast, diags) = parse_str("enum D { A, B, }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match &stmt.kind {
            crate::StmtKind::EnumDecl { members, .. } => assert_eq!(members.len(), 2),
            _ => panic!("expected EnumDecl"),
        }
    }

    #[test]
    fn parse_function_empty_params() {
        let (ast, diags) = parse_str("function noop(): void { }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function { ref params, .. } => assert!(params.is_empty()),
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_generic_function_single_param() {
        let (ast, diags) = parse_str("function identity<T>(x: T): T { return x; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function {
                ref name,
                ref generics,
                ref params,
                ..
            } => {
                assert_eq!(name.name, "identity");
                assert_eq!(generics.len(), 1);
                assert_eq!(generics[0].name, "T");
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].name.name, "x");
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_generic_function_multiple_params() {
        let (ast, diags) = parse_str("function pair<T, U>(a: T, b: U): T { return a; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function { ref generics, .. } => {
                assert_eq!(generics.len(), 2);
                assert_eq!(generics[0].name, "T");
                assert_eq!(generics[1].name, "U");
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_non_generic_function_has_empty_generics() {
        let (ast, diags) = parse_str("function noop(): void { }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function { ref generics, .. } => assert!(generics.is_empty()),
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_empty_generic_list_diagnoses() {
        let (_ast, diags) = parse_str("function f<>(): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Type parameter list cannot be empty.")),
            "expected empty-generic-list diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_trailing_comma_in_generic_list_ok() {
        let (ast, diags) = parse_str("function f<T,>(): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::Function { ref generics, .. } => assert_eq!(generics.len(), 1),
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_generic_call_single_type_arg() {
        let (ast, diags) = parse_str("identity<number>(42);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Expr(call_id) = stmt.kind else {
            panic!("expected Expr stmt");
        };
        match &ast.try_expr(call_id).unwrap().kind {
            crate::ExprKind::Call {
                type_args, args, ..
            } => {
                let ta = type_args.as_ref().expect("type_args set for generic call");
                assert_eq!(ta.len(), 1);
                assert_eq!(args.len(), 1);
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    #[test]
    fn parse_generic_call_trailing_comma_ok() {
        let (ast, diags) = parse_str("identity<number,>(42);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Expr(call_id) = stmt.kind else {
            panic!("expected Expr stmt");
        };
        match &ast.try_expr(call_id).unwrap().kind {
            crate::ExprKind::Call {
                type_args, args, ..
            } => {
                assert_eq!(type_args.as_ref().expect("type_args set").len(), 1);
                assert_eq!(args.len(), 1);
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    #[test]
    fn parse_generic_call_multi_type_args() {
        let (ast, diags) = parse_str("pair<number, string>(1, \"x\");");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Expr(call_id) = stmt.kind else {
            panic!("expected Expr stmt");
        };
        match &ast.try_expr(call_id).unwrap().kind {
            crate::ExprKind::Call { type_args, .. } => {
                let ta = type_args.as_ref().expect("type_args set for generic call");
                assert_eq!(ta.len(), 2);
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    #[test]
    fn parse_comparison_chain_unaffected_by_generic_lookahead() {
        let (ast, diags) = parse_str("let z = a < b > c;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!(
            !ast_contains_call_with_type_args(&ast),
            "should not have parsed any generic call",
        );
    }

    #[test]
    fn parse_lt_with_paren_rhs_is_comparison_not_generic() {
        let (ast, diags) = parse_str("let z = a < (b);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!(!ast_contains_call_with_type_args(&ast));
    }

    #[test]
    fn parse_generic_call_no_args() {
        let (ast, diags) = parse_str("none<number>();");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Expr(call_id) = stmt.kind else {
            panic!("expected Expr stmt");
        };
        match &ast.try_expr(call_id).unwrap().kind {
            crate::ExprKind::Call {
                type_args, args, ..
            } => {
                assert_eq!(type_args.as_ref().unwrap().len(), 1);
                assert!(args.is_empty());
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    fn ast_contains_call_with_type_args(ast: &crate::Ast) -> bool {
        for id in 0..ast.top_level.len() {
            let stmt = ast.try_stmt(ast.top_level[id]).unwrap();
            if walk_stmt_for_typed_call(ast, stmt) {
                return true;
            }
        }
        false
    }

    fn walk_stmt_for_typed_call(ast: &crate::Ast, stmt: &crate::Stmt) -> bool {
        match &stmt.kind {
            crate::StmtKind::Let { value, .. } | crate::StmtKind::Const { value, .. } => {
                walk_expr_for_typed_call(ast, *value)
            }
            crate::StmtKind::Expr(e) => walk_expr_for_typed_call(ast, *e),
            crate::StmtKind::Block(stmts) => stmts
                .iter()
                .any(|sid| walk_stmt_for_typed_call(ast, ast.try_stmt(*sid).unwrap())),
            _ => false,
        }
    }

    fn walk_expr_for_typed_call(ast: &crate::Ast, id: crate::ExprId) -> bool {
        match &ast.try_expr(id).unwrap().kind {
            crate::ExprKind::Call {
                type_args: Some(_), ..
            } => true,
            crate::ExprKind::Call { callee, args, .. } => {
                walk_expr_for_typed_call(ast, *callee)
                    || args.iter().any(|a| walk_expr_for_typed_call(ast, *a))
            }
            crate::ExprKind::Binary { lhs, rhs, .. } => {
                walk_expr_for_typed_call(ast, *lhs) || walk_expr_for_typed_call(ast, *rhs)
            }
            crate::ExprKind::Unary { operand, .. } => walk_expr_for_typed_call(ast, *operand),
            crate::ExprKind::Paren(e) => walk_expr_for_typed_call(ast, *e),
            crate::ExprKind::FieldAccess { receiver, .. } => {
                walk_expr_for_typed_call(ast, *receiver)
            }
            crate::ExprKind::IndexAccess { receiver, index } => {
                walk_expr_for_typed_call(ast, *receiver) || walk_expr_for_typed_call(ast, *index)
            }
            _ => false,
        }
    }

    #[test]
    fn parse_function_body_with_statements() {
        let (ast, diags) = parse_str("function g(x: number): number { let y = x; y; }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function { body, .. } => {
                let block = ast.try_stmt(body).unwrap();
                match block.kind {
                    crate::StmtKind::Block(ref v) => assert_eq!(v.len(), 2),
                    _ => panic!("expected Block"),
                }
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn function_missing_return_type_diagnoses() {
        let (ast, diags) = parse_str("function f() { }");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "expected `:` and return type");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn method_missing_return_type_still_reads_the_body() {
        let (_ast, diags) = parse_str(
            "class Box {\n  async run() {\n    const x = await f();\n    return x;\n  }\n  ok(): void {}\n}",
        );
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "`async` functions are not supported",
                "expected `:` and return type",
                "`await` is not supported"
            ],
            "{diags:?}"
        );
        assert_eq!(
            diags[1].help,
            ["write the return type: `run(…): T { … }`, with `void` when it returns nothing"]
        );
    }

    #[test]
    fn an_unclosed_method_body_leaves_the_next_declaration_alone() {
        let (ast, diags) =
            parse_str("class Box {\n  a() { return 1;\n}\nfunction main(): number { return 0; }");
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            ["expected `:` and return type", "'}' expected."],
            "{diags:?}"
        );
        assert_eq!(ast.top_level.len(), 1, "`main` is still declared");
    }

    #[test]
    fn every_declaration_after_an_unclosed_method_body_is_kept() {
        for next in [
            "class B { ok(): number { return 2; } }",
            "interface I { a: number; }",
            "enum E { A }",
            "type X = number;",
            "import * as fs from \"submilli:fs\";",
            "async function g(): number { return 1; }",
        ] {
            let source = format!(
                "class A {{\n  bad() {{\n    return 1;\n}}\n{next}\nfunction main(): void {{}}"
            );
            let (ast, diags) = parse_str(&source);
            let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
            let expected_async = next.starts_with("async");
            let mut expected = vec!["expected `:` and return type", "'}' expected."];
            if expected_async {
                expected.push("`async` functions are not supported");
            }
            assert_eq!(messages, expected, "{next}: {diags:?}");
            assert_eq!(
                ast.top_level.len(),
                2,
                "{next} and `main` are kept: {diags:?}"
            );
        }
    }

    #[test]
    fn a_failed_statement_leaves_the_next_declaration_to_be_parsed() {
        for (source, kept) in [
            ("let x = 1 +\nimport { exists } from \"submilli:fs\";", 1),
            ("const y =\nclass C {}\nfunction main(): void {}", 2),
            (
                "interface I {\n  a: number;\nimport * as fs from \"submilli:fs\";",
                1,
            ),
        ] {
            let (ast, diags) = parse_str(source);
            assert_eq!(diags.len(), 1, "{source}: {diags:?}");
            assert_eq!(ast.top_level.len(), kept, "{source}: {diags:?}");
        }
    }

    #[test]
    fn a_dynamic_import_after_a_failed_statement_reports_once() {
        for source in [
            "const m = import(\"submilli:fs\");\nclass C {}",
            "const d = import.meta.dirname;\nclass C {}",
        ] {
            let (_ast, diags) = parse_str(source);
            assert_eq!(diags.len(), 1, "{source}: {diags:?}");
        }
    }

    #[test]
    fn members_named_like_declarations_after_a_bad_method_stay_members() {
        let (_ast, diags) = parse_str(
            "class A {\n  bad() {}\n  type: number = 1;\n  function(): void {}\n  declare(): void {}\n  async(): void {}\n}",
        );
        assert_eq!(diags.len(), 1, "{diags:?}");
    }

    #[test]
    fn every_member_after_a_bad_method_is_still_read() {
        let (_ast, diags) = parse_str(
            "class A {\n  a() { return 1; }\n  x: number = 1;\n  get g(): number { return 1; }\n  constructor() {}\n  b() {}\n  ok(): void {}\n}\nclass B {\n  c() {}\n}",
        );
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(messages, ["expected `:` and return type"; 3], "{diags:?}");
    }

    #[test]
    fn a_member_failing_after_a_type_literal_reports_once() {
        let (_ast, diags) = parse_str("class A {\n  x: { a: number } 5\n}");
        assert_eq!(diags.len(), 1, "{diags:?}");
    }

    #[test]
    fn multiple_declarators_become_one_statement_each() {
        let (ast, diags) = parse_str("let a = 0, b: string = \"s\", [c] = [1];");
        assert!(diags.is_empty(), "{diags:?}");
        let kinds: Vec<&crate::StmtKind> = ast
            .top_level
            .iter()
            .map(|id| &ast.try_stmt(*id).unwrap().kind)
            .collect();
        assert!(
            matches!(
                kinds.as_slice(),
                [
                    crate::StmtKind::Let { name: a, ty: None, .. },
                    crate::StmtKind::Let { name: b, ty: Some(_), .. },
                    crate::StmtKind::LetPattern { .. },
                ] if a.name == "a" && b.name == "b"
            ),
            "{kinds:?}"
        );
    }

    #[test]
    fn declarators_keep_their_own_spans() {
        let source = "const a = 1, b = 2;";
        let (ast, diags) = parse_str(source);
        assert!(diags.is_empty(), "{diags:?}");
        let spans: Vec<&str> = ast
            .top_level
            .iter()
            .map(|id| {
                let span = ast.try_stmt(*id).unwrap().span;
                &source[span.start as usize..span.end as usize]
            })
            .collect();
        assert_eq!(spans, ["const a = 1", "b = 2;"]);
    }

    #[test]
    fn only_a_named_let_is_offered_an_empty_start() {
        let empty = "or declare one that starts empty: `let name: T | undefined;`";
        for (source, offered) in [
            ("let x: string 5;", true),
            ("const x: string;", false),
            ("let { x }: { x: string };", false),
        ] {
            let (_ast, diags) = parse_str(source);
            assert_eq!(
                diags[0].help.iter().any(|help| help == empty),
                offered,
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn a_declarator_missing_its_initializer_is_reported_at_it() {
        let (_ast, diags) = parse_str("const a = 1, b;");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "'const' declarations must be initialized."
        );
        assert_eq!(diags[0].span.start, 14, "{diags:?}");
        let (_ast, diags) = parse_str("let a = 1, ;");
        assert_eq!(
            diags[0].message, "Variable declaration expected.",
            "{diags:?}"
        );
    }

    #[test]
    fn a_typed_declarator_without_a_value_may_precede_another() {
        let (ast, diags) = parse_str("let a: number | undefined, b = 1;");
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(ast.top_level.len(), 2);
    }

    #[test]
    fn declarators_stay_in_their_block() {
        let (ast, diags) = parse_str("function f(): void { let a = 1, b = 2; }\nlet c = 3;");
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(
            ast.top_level.len(),
            2,
            "the block's declarators don't leak out"
        );
    }

    #[test]
    fn every_exported_declarator_is_exported() {
        let (ast, diags) = parse_str("export const a = 1, b = 2;");
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(ast.top_level.len(), 2);
        let exported: Vec<crate::StmtId> =
            ast.exported_decls.iter().map(|decl| decl.stmt).collect();
        assert_eq!(exported, ast.top_level);
    }

    #[test]
    fn a_for_head_holds_every_declarator() {
        let (ast, diags) = parse_str("for (let i = 0, j = 10; i < j; i++, j--) {}");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::For { init, update, .. } = &single_stmt(&ast).kind else {
            panic!("expected For");
        };
        assert_eq!(init.len(), 2);
        let (ast2, diags) = parse_str("for (i = 0, j = 10; i < j; i++) {}");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::For { init: assigns, .. } = &single_stmt(&ast2).kind else {
            panic!("expected For");
        };
        assert_eq!(assigns.len(), 2);
        let update = ast.try_stmt(update.unwrap()).unwrap();
        assert!(
            matches!(&update.kind, crate::StmtKind::Block(stmts) if stmts.len() == 2),
            "{update:?}"
        );
    }

    #[test]
    fn missing_return_type_still_reads_the_body() {
        let (_ast, diags) = parse_str(
            "async function main() {\n  const x = await f();\n  if (x) { return 1; }\n  return 2;\n}\nfunction g(): void {}",
        );
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "`async` functions are not supported",
                "expected `:` and return type",
                "`await` is not supported"
            ],
            "{diags:?}"
        );
        assert_eq!(
            diags[1].help,
            [
                "write the return type: `function main(…): T { … }`, with `void` when it returns nothing"
            ]
        );
    }

    #[test]
    fn function_missing_param_type_diagnoses() {
        let (ast, diags) = parse_str("function f(a): void { }");
        assert!(!diags.is_empty());
        assert_eq!(
            diags[0].message,
            "Parameter 'a' implicitly has an 'any' type."
        );
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn function_missing_name_diagnoses() {
        let (ast, diags) = parse_str("function (x: number): void { }");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "Identifier expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn function_trailing_param_comma_ok() {
        let (ast, diags) = parse_str("function f(a: number,): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        match single_stmt(&ast).kind {
            crate::StmtKind::Function { ref params, .. } => assert_eq!(params.len(), 1),
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn function_missing_open_brace_diagnoses() {
        let (ast, diags) = parse_str("function f(): void");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "'{' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn snapshot_function_declaration() {
        let (ast, diags) =
            parse_str("function add(a: number, b: number): number { let sum = a + b; sum; }");
        assert!(diags.is_empty());
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn rest_param_basic_parses() {
        let (_, diags) = parse_str("function sum(...nums: number[]): number { return 0; }");
        assert!(diags.is_empty(), "expected clean parse, got {diags:?}");
    }

    #[test]
    fn rest_param_with_fixed_prefix_parses() {
        let (_, diags) =
            parse_str("function tag(label: string, ...vals: number[]): string { return label; }");
        assert!(diags.is_empty(), "expected clean parse, got {diags:?}");
    }

    #[test]
    fn rest_param_in_arrow_parses() {
        let (_, diags) = parse_str("const f = (...n: number[]) => n.length;");
        assert!(diags.is_empty(), "expected clean parse, got {diags:?}");
    }

    #[test]
    fn rest_param_in_function_type_annotation_parses() {
        let (_, diags) =
            parse_str("let f: (a: number, ...rest: string[]) => void = (a, ...r) => {};");
        assert!(diags.is_empty(), "expected clean parse, got {diags:?}");
    }

    #[test]
    fn rest_param_not_last_rejected() {
        let (_, diags) = parse_str("function f(...xs: number[], y: number): void {}");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("A rest parameter must be last in a parameter list.")),
            "expected 'must be last' diagnostic, got {diags:?}",
        );
    }

    #[test]
    fn rest_param_with_default_rejected() {
        let (_, diags) = parse_str("function f(...xs: number[] = []): void {}");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("A rest parameter cannot have an initializer.")),
            "expected default-rejection diagnostic, got {diags:?}",
        );
    }

    #[test]
    fn rest_param_without_annotation_rejected() {
        let (_, diags) = parse_str("function f(...xs): void {}");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Rest parameter 'xs' implicitly has an 'any[]' type.")),
            "expected missing-annotation diagnostic, got {diags:?}",
        );
    }

    #[test]
    fn rest_param_destructured_rejected() {
        let (_, diags) = parse_str("function f(...{a, b}): void {}");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("rest parameter cannot be destructured")),
            "expected destructured-rejection diagnostic, got {diags:?}",
        );
    }

    #[test]
    fn rest_param_in_function_type_with_non_array_rejected() {
        let (_, diags) = parse_str("let f: (...xs: number) => void = () => {};");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("A rest parameter must be of an array type.")),
            "expected non-array-type diagnostic, got {diags:?}",
        );
    }

    fn call(e: &crate::Expr) -> (crate::ExprId, &[crate::ExprId]) {
        match e.kind {
            crate::ExprKind::Call {
                callee, ref args, ..
            } => (callee, args.as_slice()),
            _ => panic!("expected Call, got {:?}", e.kind),
        }
    }

    #[test]
    fn parse_call_no_args() {
        let (ast, diags) = parse_str("f();");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (callee, args) = call(outer);
        assert!(matches!(
            ast.try_expr(callee).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert!(args.is_empty());
        assert_eq!(outer.span, crate::Span::new(F, 0, 3).unwrap());
    }

    #[test]
    fn parse_call_one_arg() {
        let (ast, diags) = parse_str("f(1);");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (callee, args) = call(outer);
        assert!(matches!(
            ast.try_expr(callee).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(args.len(), 1);
        assert_eq!(
            ast.try_expr(args[0]).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
    }

    #[test]
    fn parse_call_three_args() {
        let (ast, diags) = parse_str("f(1, 2, 3);");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (_callee, args) = call(outer);
        assert_eq!(args.len(), 3);
        assert_eq!(
            ast.try_expr(args[0]).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
        assert_eq!(
            ast.try_expr(args[1]).unwrap().kind,
            crate::ExprKind::Number(2.0)
        );
        assert_eq!(
            ast.try_expr(args[2]).unwrap().kind,
            crate::ExprKind::Number(3.0)
        );
    }

    #[test]
    fn parse_call_nested() {
        let (ast, diags) = parse_str("f(g(x));");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (_callee, args) = call(outer);
        assert_eq!(args.len(), 1);
        let (_inner_callee, inner_args) = call(ast.try_expr(args[0]).unwrap());
        assert_eq!(inner_args.len(), 1);
        assert!(matches!(
            ast.try_expr(inner_args[0]).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn parse_curried_call() {
        let (ast, diags) = parse_str("f()(x);");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (callee, args) = call(outer);
        assert_eq!(args.len(), 1);
        let (_inner_callee, inner_args) = call(ast.try_expr(callee).unwrap());
        assert!(inner_args.is_empty());
    }

    #[test]
    fn unary_binds_looser_than_call() {
        let (ast, diags) = parse_str("-f();");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, operand) = unary(outer);
        assert_eq!(op, crate::UnOp::Neg);
        let (_callee, args) = call(ast.try_expr(operand).unwrap());
        assert!(args.is_empty());
    }

    #[test]
    fn call_inside_binary() {
        let (ast, diags) = parse_str("f() + 1;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (op, lhs, rhs) = binary(outer);
        assert_eq!(op, crate::BinOp::Add);
        let (_callee, args) = call(ast.try_expr(lhs).unwrap());
        assert!(args.is_empty());
        assert_eq!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
    }

    #[test]
    fn call_with_complex_args() {
        let (ast, diags) = parse_str("f(1 + 2, g(x));");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (_callee, args) = call(outer);
        assert_eq!(args.len(), 2);
        let (op, ..) = binary(ast.try_expr(args[0]).unwrap());
        assert_eq!(op, crate::BinOp::Add);
        let (_, inner_args) = call(ast.try_expr(args[1]).unwrap());
        assert_eq!(inner_args.len(), 1);
    }

    #[test]
    fn call_trailing_comma_ok() {
        let (ast, diags) = parse_str("f(1, 2,);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let (_callee, args) = call(expr_of_single_stmt(&ast));
        assert_eq!(args.len(), 2);
    }

    #[test]
    fn unclosed_call_diagnoses() {
        let (ast, diags) = parse_str("f(1, 2");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "')' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn call_expression_statement() {
        let (ast, diags) = parse_str(r#"greet("world");"#);
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (callee, args) = call(outer);
        assert!(matches!(
            ast.try_expr(callee).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(args.len(), 1);
        assert_eq!(
            ast.try_expr(args[0]).unwrap().kind,
            crate::ExprKind::String("world".to_string())
        );
    }

    #[test]
    fn snapshot_multi_call_program() {
        let (ast, diags) = parse_str("f(); g(1); h(f(2), 3);");
        assert!(diags.is_empty());
        assert_eq!(ast.top_level.len(), 3);
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn parse_if_simple() {
        let (ast, diags) = parse_str("if (a) { }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                assert!(matches!(
                    ast.try_expr(condition).unwrap().kind,
                    crate::ExprKind::Identifier(_)
                ));
                assert!(matches!(
                    ast.try_stmt(then_block).unwrap().kind,
                    crate::StmtKind::Block(ref v) if v.is_empty()
                ));
                assert!(else_block.is_none());
            }
            _ => panic!("expected If"),
        }
    }

    #[test]
    fn parse_if_else() {
        let (ast, diags) = parse_str("if (a) { } else { }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::If { else_block, .. } => {
                let else_id = else_block.expect("expected else block");
                assert!(matches!(
                    ast.try_stmt(else_id).unwrap().kind,
                    crate::StmtKind::Block(ref v) if v.is_empty()
                ));
            }
            _ => panic!("expected If"),
        }
    }

    #[test]
    fn parse_else_if_chain() {
        let (ast, diags) = parse_str("if (a) { } else if (b) { } else { }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        let crate::StmtKind::If {
            else_block: Some(inner_id),
            ..
        } = stmt.kind
        else {
            panic!("expected outer If with else_block");
        };
        let inner = ast.try_stmt(inner_id).unwrap();
        let crate::StmtKind::If {
            else_block: Some(tail_id),
            ..
        } = inner.kind
        else {
            panic!("expected inner If for `else if`");
        };
        assert!(matches!(
            ast.try_stmt(tail_id).unwrap().kind,
            crate::StmtKind::Block(_)
        ));
    }

    #[test]
    fn parse_if_with_body_statements() {
        let (ast, diags) = parse_str("if (a) { let x = 1; }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::If { then_block, .. } => {
                let crate::StmtKind::Block(ref body) = ast.try_stmt(then_block).unwrap().kind
                else {
                    panic!("expected Block")
                };
                assert_eq!(body.len(), 1);
            }
            _ => panic!("expected If"),
        }
    }

    #[test]
    fn parse_if_braceless_body() {
        let (ast, diags) = parse_str("if (a) return b;");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::If {
            then_block,
            else_block,
            ..
        } = stmt.kind
        else {
            panic!("expected If");
        };
        let crate::StmtKind::Block(ref body) = ast.try_stmt(then_block).unwrap().kind else {
            panic!("braceless body should wrap in a Block");
        };
        assert_eq!(body.len(), 1);
        assert!(matches!(
            ast.try_stmt(body[0]).unwrap().kind,
            crate::StmtKind::Return(_)
        ));
        assert!(else_block.is_none());
    }

    #[test]
    fn parse_braceless_dangling_else_binds_nearest_if() {
        // `else` attaches to the inner `if`, not the outer one.
        let (ast, diags) = parse_str("if (a) if (b) x(); else y();");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::If {
            then_block,
            else_block: outer_else,
            ..
        } = single_stmt(&ast).kind
        else {
            panic!("expected outer If");
        };
        assert!(outer_else.is_none(), "else must bind to the inner if");
        let crate::StmtKind::Block(ref body) = ast.try_stmt(then_block).unwrap().kind else {
            panic!("expected wrapped Block");
        };
        let crate::StmtKind::If {
            else_block: Some(_),
            ..
        } = ast.try_stmt(body[0]).unwrap().kind
        else {
            panic!("inner If should own the else");
        };
    }

    #[test]
    fn parse_while_braceless_body() {
        let (ast, diags) = parse_str("while (a) x();");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::While { body, .. } = single_stmt(&ast).kind else {
            panic!("expected While");
        };
        assert!(matches!(
            ast.try_stmt(body).unwrap().kind,
            crate::StmtKind::Block(ref v) if v.len() == 1
        ));
    }

    #[test]
    fn parse_loop_with_empty_body() {
        for src in [
            "while (a());",
            "for (const x of xs);",
            "for (let i = 0; i < 3; i++);",
            "do ; while (a());",
        ] {
            let (ast, diags) = parse_str(src);
            assert!(diags.is_empty(), "{src}: {diags:?}");
            let body = match single_stmt(&ast).kind {
                crate::StmtKind::While { body, .. }
                | crate::StmtKind::DoWhile { body, .. }
                | crate::StmtKind::For { body, .. }
                | crate::StmtKind::ForOf { body, .. } => body,
                ref other => panic!("{src}: expected a loop, got {other:?}"),
            };
            assert!(
                matches!(ast.try_stmt(body).unwrap().kind, crate::StmtKind::Block(ref v) if v.is_empty()),
                "{src}"
            );
        }
    }

    #[test]
    fn parse_if_with_empty_body_is_an_error() {
        let (_ast, diags) = parse_str("if (a);");
        assert_eq!(
            diags[0].message,
            "The body of an 'if' statement cannot be the empty statement."
        );
    }

    #[test]
    fn parse_empty_branch_body_reports_once() {
        let (_ast, diags) = parse_str("if (a) ; else b();");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "The body of an 'if' statement cannot be the empty statement."
        );
        let (_ast, diags) = parse_str("if (a) b(); else ;");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].message, "`else` has an empty body");
        // One diagnostic per stray `;`, and the `else if` chain still parses.
        let (_ast, diags) = parse_str("if (a) ; else if (b) ; else ;");
        let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "The body of an 'if' statement cannot be the empty statement.",
                "The body of an 'if' statement cannot be the empty statement.",
                "`else` has an empty body"
            ]
        );
    }

    #[test]
    fn parse_for_of_braceless_body() {
        let (ast, diags) = parse_str("for (const x of xs) f(x);");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::ForOf { body, .. } = single_stmt(&ast).kind else {
            panic!("expected ForOf");
        };
        assert!(matches!(
            ast.try_stmt(body).unwrap().kind,
            crate::StmtKind::Block(ref v) if v.len() == 1
        ));
    }

    #[test]
    fn parse_nested_if() {
        let (ast, diags) = parse_str("if (a) { if (b) { } }");
        assert!(diags.is_empty());
        let outer = single_stmt(&ast);
        let crate::StmtKind::If { then_block, .. } = outer.kind else {
            panic!("expected outer If");
        };
        let crate::StmtKind::Block(ref body) = ast.try_stmt(then_block).unwrap().kind else {
            panic!("expected Block")
        };
        assert_eq!(body.len(), 1);
        assert!(matches!(
            ast.try_stmt(body[0]).unwrap().kind,
            crate::StmtKind::If { .. }
        ));
    }

    #[test]
    fn if_missing_open_paren_diagnoses() {
        let (ast, diags) = parse_str("if a { }");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "'(' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn if_missing_close_paren_diagnoses() {
        let (ast, diags) = parse_str("if (a { }");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "')' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn if_braceless_body_parses() {
        let (ast, diags) = parse_str("if (a) x;");
        assert!(diags.is_empty(), "{diags:?}");
        let crate::StmtKind::If { then_block, .. } = single_stmt(&ast).kind else {
            panic!("expected If");
        };
        assert!(matches!(
            ast.try_stmt(then_block).unwrap().kind,
            crate::StmtKind::Block(ref v) if v.len() == 1
        ));
    }

    #[test]
    fn snapshot_else_if_chain() {
        let (ast, diags) = parse_str("if (a) { } else if (b) { } else { }");
        assert!(diags.is_empty());
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn parse_while_simple() {
        let (ast, diags) = parse_str("while (a) { }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::While { condition, body } => {
                assert!(matches!(
                    ast.try_expr(condition).unwrap().kind,
                    crate::ExprKind::Identifier(_)
                ));
                assert!(matches!(
                    ast.try_stmt(body).unwrap().kind,
                    crate::StmtKind::Block(ref v) if v.is_empty()
                ));
            }
            _ => panic!("expected While"),
        }
    }

    #[test]
    fn parse_while_with_body() {
        let (ast, diags) = parse_str("while (a) { x; y; }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        let crate::StmtKind::While { body, .. } = stmt.kind else {
            panic!("expected While");
        };
        let crate::StmtKind::Block(ref stmts) = ast.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        assert_eq!(stmts.len(), 2);
    }

    #[test]
    fn while_missing_paren_diagnoses() {
        let (ast, diags) = parse_str("while a { }");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "'(' expected.");
        assert!(ast.top_level.is_empty());
    }

    #[test]
    fn parse_for_all_slots() {
        let (ast, diags) = parse_str("for (let i = 0; i < 10; i = i + 1) { x; }");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::For {
            init,
            condition,
            update,
            body,
        } = &stmt.kind
        else {
            panic!("expected For");
        };
        assert!(!init.is_empty(), "init missing");
        assert!(condition.is_some(), "condition missing");
        assert!(update.is_some(), "update missing");
        assert!(matches!(
            ast.try_stmt(*body).unwrap().kind,
            crate::StmtKind::Block(_)
        ));
    }

    #[test]
    fn parse_for_empty_slots() {
        let (ast, diags) = parse_str("for (;;) { break; }");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::For {
            init,
            condition,
            update,
            ..
        } = &stmt.kind
        else {
            panic!("expected For");
        };
        assert!(init.is_empty() && condition.is_none() && update.is_none());
    }

    #[test]
    fn parse_for_of_const_binding() {
        let (ast, diags) = parse_str("for (const x of arr) { y; }");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::ForOf {
            binding_kind,
            ref name,
            ref ty,
            ..
        } = stmt.kind
        else {
            panic!("expected ForOf");
        };
        assert!(matches!(binding_kind, crate::BindingKind::Const));
        assert_eq!(name.name, "x");
        assert!(ty.is_none());
    }

    #[test]
    fn parse_for_of_let_with_annotation() {
        let (ast, diags) = parse_str("for (let x: number of arr) { y; }");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::ForOf {
            binding_kind,
            ref ty,
            ..
        } = stmt.kind
        else {
            panic!("expected ForOf");
        };
        assert!(matches!(binding_kind, crate::BindingKind::Let));
        assert!(ty.is_some());
    }

    #[test]
    fn parse_do_while_simple() {
        let (ast, diags) = parse_str("do { x; } while (a);");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        assert!(matches!(stmt.kind, crate::StmtKind::DoWhile { .. }));
    }

    #[test]
    fn parse_break_and_continue() {
        let (ast, diags) = parse_str("while (a) { break; continue; }");
        assert!(diags.is_empty(), "{diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::While { body, .. } = stmt.kind else {
            panic!("expected While");
        };
        let crate::StmtKind::Block(ref stmts) = ast.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        assert!(matches!(
            ast.try_stmt(stmts[0]).unwrap().kind,
            crate::StmtKind::Break
        ));
        assert!(matches!(
            ast.try_stmt(stmts[1]).unwrap().kind,
            crate::StmtKind::Continue
        ));
    }

    #[test]
    fn parse_bare_return_in_function() {
        let (ast, diags) = parse_str("function f(): void { return; }");
        assert!(diags.is_empty());
        let f = single_stmt(&ast);
        let crate::StmtKind::Function { body, .. } = f.kind else {
            panic!("expected Function");
        };
        let crate::StmtKind::Block(ref stmts) = ast.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        assert_eq!(stmts.len(), 1);
        match ast.try_stmt(stmts[0]).unwrap().kind {
            crate::StmtKind::Return(None) => {}
            _ => panic!("expected Return(None)"),
        }
    }

    #[test]
    fn parse_return_with_value() {
        let (ast, diags) = parse_str("function f(): number { return 1; }");
        assert!(diags.is_empty());
        let f = single_stmt(&ast);
        let crate::StmtKind::Function { body, .. } = f.kind else {
            panic!("expected Function");
        };
        let crate::StmtKind::Block(ref stmts) = ast.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        match ast.try_stmt(stmts[0]).unwrap().kind {
            crate::StmtKind::Return(Some(value)) => {
                assert_eq!(
                    ast.try_expr(value).unwrap().kind,
                    crate::ExprKind::Number(1.0)
                );
            }
            _ => panic!("expected Return(Some)"),
        }
    }

    #[test]
    fn parse_return_with_expression() {
        let (ast, diags) = parse_str("function f(): number { return 1 + 2; }");
        assert!(diags.is_empty());
        let f = single_stmt(&ast);
        let crate::StmtKind::Function { body, .. } = f.kind else {
            panic!("expected Function");
        };
        let crate::StmtKind::Block(ref stmts) = ast.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        match ast.try_stmt(stmts[0]).unwrap().kind {
            crate::StmtKind::Return(Some(value)) => {
                let (op, ..) = binary(ast.try_expr(value).unwrap());
                assert_eq!(op, crate::BinOp::Add);
            }
            _ => panic!("expected Return(Some(Binary))"),
        }
    }

    #[test]
    fn return_missing_semicolon_diagnoses() {
        let (_, diags) = parse_str("function f(): number { return x x; }");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "';' expected.");
    }

    #[test]
    fn parse_bare_block() {
        let (ast, diags) = parse_str("{ x; y; }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Block(ref stmts) = stmt.kind else {
            panic!("expected Block");
        };
        assert_eq!(stmts.len(), 2);
    }

    #[test]
    fn parse_empty_bare_block() {
        let (ast, diags) = parse_str("{ }");
        assert!(diags.is_empty());
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Block(ref stmts) = stmt.kind else {
            panic!("expected Block");
        };
        assert!(stmts.is_empty());
    }

    #[test]
    fn parse_nested_bare_blocks() {
        let (ast, diags) = parse_str("{ { } }");
        assert!(diags.is_empty());
        let outer = single_stmt(&ast);
        let crate::StmtKind::Block(ref stmts) = outer.kind else {
            panic!("expected outer Block");
        };
        assert_eq!(stmts.len(), 1);
        assert!(matches!(
            ast.try_stmt(stmts[0]).unwrap().kind,
            crate::StmtKind::Block(ref v) if v.is_empty()
        ));
    }

    #[test]
    fn snapshot_function_with_if_and_return() {
        let source = "function isPositive(n: number): boolean {\n  if (n > 0) {\n    return true;\n  } else {\n    return false;\n  }\n}";
        let (ast, diags) = parse_str(source);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        insta::assert_debug_snapshot!(ast);
    }

    fn object_literal(e: &crate::Expr) -> &[crate::ObjectLiteralMember] {
        match e.kind {
            crate::ExprKind::ObjectLiteral { ref members } => members.as_slice(),
            _ => panic!("expected ObjectLiteral, got {:?}", e.kind),
        }
    }

    fn object_literal_field(m: &crate::ObjectLiteralMember) -> &crate::ObjectLiteralField {
        match m {
            crate::ObjectLiteralMember::Field(f) => f,
            crate::ObjectLiteralMember::Spread { .. }
            | crate::ObjectLiteralMember::Computed { .. } => {
                panic!("expected Field member, got Spread")
            }
        }
    }

    fn array_literal(e: &crate::Expr) -> &[crate::ArrayLiteralElement] {
        match e.kind {
            crate::ExprKind::ArrayLiteral { ref elements } => elements.as_slice(),
            _ => panic!("expected ArrayLiteral, got {:?}", e.kind),
        }
    }

    fn array_literal_value(el: &crate::ArrayLiteralElement) -> crate::ExprId {
        match el {
            crate::ArrayLiteralElement::Value(id) => *id,
            crate::ArrayLiteralElement::Spread { .. } => {
                panic!("expected Value element, got Spread")
            }
        }
    }

    #[test]
    fn parse_empty_object_literal() {
        let (ast, diags) = parse_str("let x = {};");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        assert!(object_literal(ast.try_expr(value).unwrap()).is_empty());
    }

    #[test]
    fn parse_object_literal_simple() {
        let (ast, diags) = parse_str("let p = { x: 1, y: 2 };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let members = object_literal(ast.try_expr(value).unwrap());
        assert_eq!(members.len(), 2);
        let f0 = object_literal_field(&members[0]);
        let f1 = object_literal_field(&members[1]);
        assert_eq!(f0.name.name, "x");
        assert_eq!(f1.name.name, "y");
        assert_eq!(
            ast.try_expr(f0.value).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
        assert_eq!(
            ast.try_expr(f1.value).unwrap().kind,
            crate::ExprKind::Number(2.0)
        );
    }

    #[test]
    fn parse_object_literal_keyword_keys() {
        let (ast, diags) = parse_str("let p = { type: 1, default: 2, null: 3, true: 4 };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let names: Vec<&str> = object_literal(ast.try_expr(value).unwrap())
            .iter()
            .map(object_literal_field)
            .map(|f| f.name.name.as_str())
            .collect();
        assert_eq!(names, vec!["type", "default", "null", "true"]);
    }

    #[test]
    fn parse_object_literal_string_key() {
        let (ast, diags) = parse_str(r#"let p = { "hello": 1 };"#);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let members = object_literal(ast.try_expr(value).unwrap());
        assert_eq!(members.len(), 1);
        let f0 = object_literal_field(&members[0]);
        assert_eq!(f0.name.name, "hello");
    }

    #[test]
    fn parse_object_literal_string_key_decodes_escape() {
        let (ast, diags) = parse_str(r#"let p = { "content\u002dtype": 1 };"#);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let members = object_literal(ast.try_expr(value).unwrap());
        assert_eq!(members.len(), 1);
        let f0 = object_literal_field(&members[0]);
        assert_eq!(f0.name.name, "content-type");
    }

    #[test]
    fn parse_object_literal_shorthand() {
        let (ast, diags) = parse_str("let p = { x, y: 2 };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let members = object_literal(ast.try_expr(value).unwrap());
        assert_eq!(members.len(), 2);
        let f0 = object_literal_field(&members[0]);
        assert_eq!(f0.name.name, "x");
        // `{ x }` desugars to `{ x: x }` — value is an identifier reference.
        assert_eq!(
            ast.try_expr(f0.value).unwrap().kind,
            crate::ExprKind::Identifier(crate::Ident {
                name: "x".into(),
                span: f0.name.span,
            })
        );
        let f1 = object_literal_field(&members[1]);
        assert_eq!(f1.name.name, "y");
        assert_eq!(
            ast.try_expr(f1.value).unwrap().kind,
            crate::ExprKind::Number(2.0)
        );
    }

    #[test]
    fn parse_object_literal_string_key_shorthand_rejected() {
        let (_ast, diags) = parse_str(r#"let p = { "x" };"#);
        assert!(
            diags.iter().any(|d| d.message.contains("':' expected.")),
            "string-key shorthand should be rejected: {diags:?}"
        );
    }

    #[test]
    fn parse_object_literal_trailing_comma() {
        let (ast, diags) = parse_str("let p = { x: 1, y: 2, };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        assert_eq!(object_literal(ast.try_expr(value).unwrap()).len(), 2);
    }

    #[test]
    fn parse_object_literal_duplicate_key_diagnoses() {
        let (_, diags) = parse_str("let p = { x: 1, x: 2 };");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "An object literal cannot have multiple properties with the same name."
        );
    }

    #[test]
    fn parse_empty_array_literal() {
        let (ast, diags) = parse_str("let xs = [];");
        assert!(diags.is_empty());
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        assert!(array_literal(ast.try_expr(value).unwrap()).is_empty());
    }

    #[test]
    fn parse_array_literal_simple() {
        let (ast, diags) = parse_str("let xs = [1, 2, 3];");
        assert!(diags.is_empty());
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let elements = array_literal(ast.try_expr(value).unwrap());
        assert_eq!(elements.len(), 3);
        assert_eq!(
            ast.try_expr(array_literal_value(&elements[0]))
                .unwrap()
                .kind,
            crate::ExprKind::Number(1.0)
        );
        assert_eq!(
            ast.try_expr(array_literal_value(&elements[2]))
                .unwrap()
                .kind,
            crate::ExprKind::Number(3.0)
        );
    }

    #[test]
    fn parse_array_literal_trailing_comma() {
        let (ast, diags) = parse_str("let xs = [1, 2,];");
        assert!(diags.is_empty());
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        assert_eq!(array_literal(ast.try_expr(value).unwrap()).len(), 2);
    }

    #[test]
    fn parse_nested_array_in_object() {
        let (ast, diags) = parse_str("let p = { items: [1, 2] };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let members = object_literal(ast.try_expr(value).unwrap());
        let f0 = object_literal_field(&members[0]);
        assert_eq!(f0.name.name, "items");
        let inner = array_literal(ast.try_expr(f0.value).unwrap());
        assert_eq!(inner.len(), 2);
    }

    #[test]
    fn parse_nested_object_in_array() {
        let (ast, diags) = parse_str("let xs = [{ x: 1 }, { x: 2 }];");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let elements = array_literal(ast.try_expr(value).unwrap());
        assert_eq!(elements.len(), 2);
        assert_eq!(
            object_literal(ast.try_expr(array_literal_value(&elements[0])).unwrap()).len(),
            1
        );
        assert_eq!(
            object_literal(ast.try_expr(array_literal_value(&elements[1])).unwrap()).len(),
            1
        );
    }

    #[test]
    fn brace_at_statement_start_is_block_not_object() {
        let (_, diags) = parse_str("{ x: 1 }");
        assert!(
            !diags.is_empty(),
            "expected a diagnostic for `x:` inside block"
        );
    }

    fn field_access(e: &crate::Expr) -> (crate::ExprId, &str) {
        match e.kind {
            crate::ExprKind::FieldAccess { receiver, ref name } => (receiver, name.name.as_str()),
            _ => panic!("expected FieldAccess, got {:?}", e.kind),
        }
    }

    fn index_access(e: &crate::Expr) -> (crate::ExprId, crate::ExprId) {
        match e.kind {
            crate::ExprKind::IndexAccess { receiver, index } => (receiver, index),
            _ => panic!("expected IndexAccess, got {:?}", e.kind),
        }
    }

    #[test]
    fn parse_field_access_simple() {
        let (ast, diags) = parse_str("a.b;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (receiver, name) = field_access(outer);
        assert!(matches!(
            ast.try_expr(receiver).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(name, "b");
    }

    #[test]
    fn parse_field_access_keyword_name() {
        let (ast, diags) = parse_str("status.type.default.null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (receiver, name) = field_access(outer);
        assert_eq!(name, "null");
        let (receiver, name) = field_access(ast.try_expr(receiver).unwrap());
        assert_eq!(name, "default");
        let (_receiver, name) = field_access(ast.try_expr(receiver).unwrap());
        assert_eq!(name, "type");
    }

    #[test]
    fn parse_field_access_chain_left_assoc() {
        let (ast, diags) = parse_str("a.b.c;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (mid_id, c) = field_access(outer);
        assert_eq!(c, "c");
        let (a_id, b) = field_access(ast.try_expr(mid_id).unwrap());
        assert_eq!(b, "b");
        assert!(matches!(
            ast.try_expr(a_id).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn parse_index_access_simple() {
        let (ast, diags) = parse_str("a[0];");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (receiver, idx) = index_access(outer);
        assert!(matches!(
            ast.try_expr(receiver).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(
            ast.try_expr(idx).unwrap().kind,
            crate::ExprKind::Number(0.0)
        );
    }

    #[test]
    fn parse_index_access_chain() {
        let (ast, diags) = parse_str("a[0][1];");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (mid_id, one) = index_access(outer);
        assert_eq!(
            ast.try_expr(one).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
        let (a_id, zero) = index_access(ast.try_expr(mid_id).unwrap());
        assert_eq!(
            ast.try_expr(zero).unwrap().kind,
            crate::ExprKind::Number(0.0)
        );
        assert!(matches!(
            ast.try_expr(a_id).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn parse_mixed_access_and_call_chain() {
        let (ast, diags) = parse_str("a.b[c].d();");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let outer = expr_of_single_stmt(&ast);
        let (callee, args) = call(outer);
        assert!(args.is_empty());
        let (idx_id, d_name) = field_access(ast.try_expr(callee).unwrap());
        assert_eq!(d_name, "d");
        let (b_id, c_idx) = index_access(ast.try_expr(idx_id).unwrap());
        assert!(matches!(
            ast.try_expr(c_idx).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        let (a_id, b_name) = field_access(ast.try_expr(b_id).unwrap());
        assert_eq!(b_name, "b");
        assert!(matches!(
            ast.try_expr(a_id).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn parse_call_then_field() {
        let (ast, diags) = parse_str("f().x;");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (call_id, x_name) = field_access(outer);
        assert_eq!(x_name, "x");
        let (_callee, args) = call(ast.try_expr(call_id).unwrap());
        assert!(args.is_empty());
    }

    #[test]
    fn parse_index_with_complex_expression() {
        let (ast, diags) = parse_str("a[i + 1];");
        assert!(diags.is_empty());
        let outer = expr_of_single_stmt(&ast);
        let (_, idx) = index_access(outer);
        let (op, ..) = binary(ast.try_expr(idx).unwrap());
        assert_eq!(op, crate::BinOp::Add);
    }

    #[test]
    fn field_access_missing_name_diagnoses() {
        let (_, diags) = parse_str("a.;");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "Identifier expected.");
    }

    #[test]
    fn parse_postfix_increment() {
        let (ast, diags) = parse_str("x++;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::PostfixUnary { op, operand } = expr.kind else {
            panic!("expected PostfixUnary, got {:?}", expr.kind);
        };
        assert_eq!(op, crate::PostfixOp::Inc);
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(expr.span, crate::Span::new(F, 0, 3).unwrap());
    }

    #[test]
    fn parse_postfix_decrement() {
        let (ast, diags) = parse_str("x--;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::PostfixUnary { op, .. } = expr.kind else {
            panic!("expected PostfixUnary");
        };
        assert_eq!(op, crate::PostfixOp::Dec);
    }

    #[test]
    fn parse_postfix_non_null_assertion() {
        let (ast, diags) = parse_str("x!;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::PostfixUnary { op, operand } = expr.kind else {
            panic!("expected PostfixUnary, got {:?}", expr.kind);
        };
        assert_eq!(op, crate::PostfixOp::NonNullAssert);
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(expr.span, crate::Span::new(F, 0, 2).unwrap());
    }

    #[test]
    fn parse_non_null_assertion_continues_chain() {
        let (ast, diags) = parse_str("x!.y;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::FieldAccess { receiver, name } = &expr.kind else {
            panic!("expected FieldAccess, got {:?}", expr.kind);
        };
        assert_eq!(name.name, "y");
        assert!(matches!(
            ast.try_expr(*receiver).unwrap().kind,
            crate::ExprKind::PostfixUnary {
                op: crate::PostfixOp::NonNullAssert,
                ..
            }
        ));
    }

    #[test]
    fn parse_postfix_on_field_access() {
        let (ast, diags) = parse_str("o.f++;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::PostfixUnary { operand, .. } = expr.kind else {
            panic!("expected PostfixUnary");
        };
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::FieldAccess { .. }
        ));
    }

    #[test]
    fn parse_postfix_on_index_access() {
        let (ast, diags) = parse_str("xs[0]++;");
        assert!(diags.is_empty());
        let expr = expr_of_single_stmt(&ast);
        let crate::ExprKind::PostfixUnary { operand, .. } = expr.kind else {
            panic!("expected PostfixUnary");
        };
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::IndexAccess { .. }
        ));
    }

    #[test]
    fn parse_postfix_terminates_chain() {
        let (_, diags) = parse_str("x++.y;");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "';' expected.");
    }

    #[test]
    fn parse_postfix_in_binary_continues() {
        let (ast, diags) = parse_str("let y = x++ + 1;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let (op, lhs, _) = binary(ast.try_expr(value).unwrap());
        assert_eq!(op, crate::BinOp::Add);
        assert!(matches!(
            ast.try_expr(lhs).unwrap().kind,
            crate::ExprKind::PostfixUnary { .. }
        ));
    }

    #[test]
    fn parse_index_assignment() {
        let (ast, diags) = parse_str("xs[0] = 1;");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::AssignIndex {
            receiver,
            index,
            value,
        } = stmt.kind
        else {
            panic!("expected AssignIndex, got {:?}", stmt.kind);
        };
        assert!(matches!(
            ast.try_expr(receiver).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
        assert_eq!(
            ast.try_expr(index).unwrap().kind,
            crate::ExprKind::Number(0.0)
        );
        assert_eq!(
            ast.try_expr(value).unwrap().kind,
            crate::ExprKind::Number(1.0)
        );
    }

    #[test]
    fn parse_for_update_postfix() {
        let (ast, diags) = parse_str("function main(): void { for (let i = 0; i < 3; i++) {} }");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        assert_eq!(ast.top_level.len(), 1);
    }

    #[test]
    fn parse_for_update_index_assignment() {
        let (ast, diags) =
            parse_str("function main(): void { for (let i = 0; i < 3; xs[i] = i) {} }");
        assert!(diags.is_empty(), "unexpected: {diags:?}");
        assert_eq!(ast.top_level.len(), 1);
    }

    #[test]
    fn index_access_missing_close_bracket_diagnoses() {
        let (_, diags) = parse_str("a[1;");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "']' expected.");
    }

    #[test]
    fn field_access_inside_object_literal_value_does_not_steal_dot() {
        let (ast, diags) = parse_str("let x = { a: 1 }.foo;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Let { value, .. } = single_stmt(&ast).kind else {
            panic!("expected Let");
        };
        let (recv_id, name) = field_access(ast.try_expr(value).unwrap());
        assert_eq!(name, "foo");
        assert_eq!(object_literal(ast.try_expr(recv_id).unwrap()).len(), 1);
    }

    fn type_of_let(stmt: &crate::Stmt) -> &crate::TypeAnnotation {
        match stmt.kind {
            crate::StmtKind::Let { ref ty, .. } => ty.as_ref().expect("expected type annotation"),
            _ => panic!("expected Let"),
        }
    }

    #[test]
    fn parse_array_type_annotation() {
        let (ast, diags) = parse_str("let xs: number[] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        match ty.kind {
            crate::TypeAnnotationKind::Array(ref inner) => {
                assert!(matches!(inner.kind, crate::TypeAnnotationKind::Name { .. }));
            }
            _ => panic!("expected Array, got {:?}", ty.kind),
        }
    }

    #[test]
    fn parse_nested_array_type_annotation() {
        let (ast, diags) = parse_str("let xs: number[][] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Array(ref inner) = ty.kind else {
            panic!("expected outer Array");
        };
        let crate::TypeAnnotationKind::Array(ref inner2) = inner.kind else {
            panic!("expected inner Array");
        };
        assert!(matches!(
            inner2.kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
    }

    #[test]
    fn parse_object_type_annotation_simple() {
        let (ast, diags) = parse_str("let p: { x: number; y: number } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object, got {:?}", ty.kind);
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name.name, "x");
        assert_eq!(fields[1].name.name, "y");
    }

    #[test]
    fn readonly_is_rejected_on_methods_accessors_and_method_signatures() {
        let source = "class K {\n\
             readonly m(): number { return 1; }\n\
             public readonly n<T>(): number { return 1; }\n\
             readonly get g(): number { return 1; }\n\
             readonly p: number = 1;\n\
             }\n\
             type T = { readonly r(a: number): boolean; readonly f: () => void };\n\
             interface I { readonly s(): void; readonly q: number; }\n";
        let (_, diags) = parse_str(source);
        let lines: Vec<usize> = diags
            .iter()
            .map(|d| {
                assert_eq!(
                    d.message,
                    "'readonly' modifier can only appear on a property declaration or index signature."
                );
                source[..d.span.start as usize].matches('\n').count() + 1
            })
            .collect();
        assert_eq!(lines, vec![2, 3, 4, 7, 8]);
    }

    #[test]
    fn parse_object_type_method_members() {
        // `m(): T` is the same member as `m: () => T`, so it parses to a function-typed
        // field — including through the `?` modifier.
        let (ast, diags) =
            parse_str("let p: { m(): number; opt?(): string; r(a: number): boolean } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object, got {:?}", ty.kind);
        };
        assert_eq!(fields.len(), 3);
        for field in fields {
            assert!(
                matches!(field.ty.kind, crate::TypeAnnotationKind::Function { .. }),
                "member `{}` should be function-typed, got {:?}",
                field.name.name,
                field.ty.kind,
            );
        }
        assert!(fields[1].optional, "`opt?()` is an optional member");
        let crate::TypeAnnotationKind::Function { ref params, .. } = fields[2].ty.kind else {
            unreachable!("checked above");
        };
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name.name, "a");
    }

    #[test]
    fn parse_object_type_annotation_with_commas() {
        let (ast, diags) = parse_str("let p: { x: number, y: number } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        assert_eq!(fields.len(), 2);
    }

    #[test]
    fn parse_object_type_annotation_empty() {
        let (ast, diags) = parse_str("let p: {} = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        assert!(fields.is_empty());
    }

    #[test]
    fn parse_object_type_with_optional_field() {
        let (ast, diags) = parse_str("let p: { id: number; nick?: string } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name.name, "id");
        assert!(!fields[0].optional);
        assert_eq!(fields[1].name.name, "nick");
        assert!(fields[1].optional);
    }

    #[test]
    fn parse_object_type_with_readonly_fields() {
        let (ast, diags) = parse_str(
            "let issue: { readonly id: string; readonly title?: string; body: string } = null;",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        let fields: Vec<(&str, bool, bool)> = fields
            .iter()
            .map(|field| (field.name.name.as_str(), field.optional, field.readonly))
            .collect();
        assert_eq!(
            fields,
            vec![
                ("id", false, true),
                ("title", true, true),
                ("body", false, false),
            ]
        );
    }

    #[test]
    fn parse_object_type_mixed_optional_and_required() {
        let (ast, diags) = parse_str("let p: { a?: number; b: string; c?: boolean } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        let opt: Vec<(&str, bool)> = fields
            .iter()
            .map(|f| (f.name.name.as_str(), f.optional))
            .collect();
        assert_eq!(opt, vec![("a", true), ("b", false), ("c", true)]);
    }

    #[test]
    fn parse_object_type_keyword_fields() {
        let (ast, diags) =
            parse_str("let p: { type: string; default?: number; null: boolean } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        let opt: Vec<(&str, bool)> = fields
            .iter()
            .map(|f| (f.name.name.as_str(), f.optional))
            .collect();
        assert_eq!(
            opt,
            vec![("type", false), ("default", true), ("null", false)]
        );
    }

    #[test]
    fn parse_object_type_quoted_fields() {
        let (ast, diags) =
            parse_str(r#"let p: { "content-type": string; "x\u002drequest-id"?: string } = null;"#);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        let opt: Vec<(&str, bool)> = fields
            .iter()
            .map(|f| (f.name.name.as_str(), f.optional))
            .collect();
        assert_eq!(opt, vec![("content-type", false), ("x-request-id", true)]);
    }

    #[test]
    fn parse_interface_with_optional_property() {
        let (ast, diags) = parse_str("interface User { id: number; deletedAt?: string; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::InterfaceDecl { ref members, .. } = stmt.kind else {
            panic!("expected interface decl");
        };
        let opt: Vec<(&str, bool)> = members
            .iter()
            .map(|m| match m {
                crate::InterfaceMember::Property { name, optional, .. } => {
                    (name.name.as_str(), *optional)
                }
                _ => panic!("expected property"),
            })
            .collect();
        assert_eq!(opt, vec![("id", false), ("deletedAt", true)]);
    }

    #[test]
    fn parse_interface_with_readonly_properties() {
        let (ast, diags) = parse_str(
            "interface Issue { readonly id: string; readonly title?: string; body: string; }",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::InterfaceDecl { ref members, .. } = stmt.kind else {
            panic!("expected interface decl");
        };
        let opt: Vec<(&str, bool, bool)> = members
            .iter()
            .map(|member| match member {
                crate::InterfaceMember::Property {
                    name,
                    optional,
                    readonly,
                    ..
                } => (name.name.as_str(), *optional, *readonly),
                _ => panic!("expected property"),
            })
            .collect();
        assert_eq!(
            opt,
            vec![
                ("id", false, true),
                ("title", true, true),
                ("body", false, false),
            ]
        );
    }

    #[test]
    fn parse_readonly_property_name_without_modifier() {
        let (ast, diags) = parse_str(
            "interface Meta { readonly: boolean; }\nlet meta: { readonly: boolean } = null;",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::InterfaceDecl { ref members, .. } =
            ast.try_stmt(ast.top_level[0]).unwrap().kind
        else {
            panic!("expected interface decl");
        };
        let crate::InterfaceMember::Property {
            ref name, readonly, ..
        } = members[0]
        else {
            panic!("expected property");
        };
        assert_eq!(name.name, "readonly");
        assert!(
            !readonly,
            "`readonly` here is the property name, not a modifier"
        );

        let ty = type_of_let(ast.try_stmt(ast.top_level[1]).unwrap());
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        assert_eq!(fields[0].name.name, "readonly");
        assert!(!fields[0].readonly);
    }

    #[test]
    fn parse_interface_keyword_members() {
        let (ast, diags) =
            parse_str("interface IssueStatus { type: string; default(): string; null: boolean; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::InterfaceDecl { ref members, .. } = stmt.kind else {
            panic!("expected interface decl");
        };
        let names: Vec<&str> = members
            .iter()
            .map(|m| match m {
                crate::InterfaceMember::Method { name, .. }
                | crate::InterfaceMember::Property { name, .. } => name.name.as_str(),
                other => panic!("unexpected member {other:?}"),
            })
            .collect();
        assert_eq!(names, vec!["type", "default", "null"]);
    }

    #[test]
    fn parse_interface_quoted_property_members() {
        let (ast, diags) = parse_str(
            r#"interface Headers { "content-type": string; "x\u002drequest-id"?: string; }"#,
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::InterfaceDecl { ref members, .. } = stmt.kind else {
            panic!("expected interface decl");
        };
        let names: Vec<(&str, bool)> = members
            .iter()
            .map(|m| match m {
                crate::InterfaceMember::Property { name, optional, .. } => {
                    (name.name.as_str(), *optional)
                }
                _ => panic!("expected property"),
            })
            .collect();
        assert_eq!(names, vec![("content-type", false), ("x-request-id", true)]);
    }

    #[test]
    fn parse_param_optional_marker() {
        let (ast, diags) = parse_str("function f(x?: number): void {}");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::Function { ref params, .. } = single_stmt(&ast).kind else {
            panic!("expected function")
        };
        assert!(params[0].optional);
        assert!(params[0].default.is_none());
    }

    #[test]
    fn parse_interface_optional_method() {
        let (ast, diags) = parse_str("interface F { foo?(x?: number): void; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::InterfaceDecl { ref members, .. } = single_stmt(&ast).kind else {
            panic!("expected interface")
        };
        let crate::InterfaceMember::Property { optional, ty, .. } = &members[0] else {
            panic!("expected callable property")
        };
        assert!(*optional);
        let crate::TypeAnnotationKind::Function { params, .. } = &ty.kind else {
            panic!("expected function type")
        };
        assert!(params[0].optional);
    }

    #[test]
    fn parse_interface_with_call_signature() {
        let (ast, diags) = parse_str("interface F { (s: string): number; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::InterfaceDecl { ref members, .. } = stmt.kind else {
            panic!("expected interface decl");
        };
        assert_eq!(members.len(), 1);
        match &members[0] {
            crate::InterfaceMember::CallSignature { params, .. } => {
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].name.name, "s");
            }
            other => panic!("expected a call signature, got {other:?}"),
        }
    }

    #[test]
    fn parse_interface_mixed_call_signature_and_method() {
        let (ast, diags) = parse_str("interface F { greet(): string; (x: number): number; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::InterfaceDecl { ref members, .. } = stmt.kind else {
            panic!("expected interface decl");
        };
        assert!(
            matches!(&members[0], crate::InterfaceMember::Method { name, .. } if name.name == "greet")
        );
        assert!(matches!(
            &members[1],
            crate::InterfaceMember::CallSignature { .. }
        ));
    }

    #[test]
    fn parse_interface_quoted_signature_names_are_methods() {
        let (ast, diags) = parse_str(
            r#"interface F { "@call"(): number; "new"(x: number): string; new (x: number): F; }"#,
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::InterfaceDecl { ref members, .. } = single_stmt(&ast).kind else {
            panic!("expected interface decl");
        };
        assert!(
            matches!(&members[0], crate::InterfaceMember::Method { name, .. } if name.name == "@call")
        );
        assert!(
            matches!(&members[1], crate::InterfaceMember::Method { name, .. } if name.name == "new")
        );
        assert!(matches!(
            &members[2],
            crate::InterfaceMember::ConstructSignature { .. }
        ));
    }

    #[test]
    fn parse_interface_rejects_generic_call_signature() {
        let (_ast, diags) = parse_str("interface F { <T>(x: T): T; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("generic call signatures")),
            "expected generic-call-signature diagnostic, got {diags:?}"
        );
    }

    #[test]
    fn parse_object_type_with_array_field() {
        let (ast, diags) = parse_str("let p: { xs: number[] } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object");
        };
        assert_eq!(fields[0].name.name, "xs");
        assert!(matches!(
            fields[0].ty.kind,
            crate::TypeAnnotationKind::Array(_)
        ));
    }

    #[test]
    fn parse_array_of_objects() {
        let (ast, diags) = parse_str("let xs: { x: number }[] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Array(ref inner) = ty.kind else {
            panic!("expected Array");
        };
        assert!(matches!(
            inner.kind,
            crate::TypeAnnotationKind::Object { .. }
        ));
    }

    #[test]
    fn parse_tuple_type_annotation() {
        let (ast, diags) = parse_str("let p: [string, number] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Tuple(ref elems) = ty.kind else {
            panic!("expected Tuple, got {:?}", ty.kind);
        };
        assert_eq!(elems.len(), 2);
        assert!(matches!(
            elems[0].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
        assert!(matches!(
            elems[1].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
    }

    #[test]
    fn parse_singleton_tuple_type() {
        let (ast, diags) = parse_str("let p: [number] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Tuple(ref elems) = ty.kind else {
            panic!("expected Tuple");
        };
        assert_eq!(elems.len(), 1);
    }

    #[test]
    fn parse_nested_tuple_type() {
        let (ast, diags) = parse_str("let p: [[number, string], boolean] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Tuple(ref outer) = ty.kind else {
            panic!("expected outer Tuple");
        };
        assert_eq!(outer.len(), 2);
        let crate::TypeAnnotationKind::Tuple(ref inner) = outer[0].kind else {
            panic!("expected inner Tuple");
        };
        assert_eq!(inner.len(), 2);
    }

    #[test]
    fn parse_array_of_tuple_type() {
        let (ast, diags) = parse_str("let xs: [string, number][] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Array(ref inner) = ty.kind else {
            panic!("expected outer Array, got {:?}", ty.kind);
        };
        assert!(matches!(inner.kind, crate::TypeAnnotationKind::Tuple(_)));
    }

    #[test]
    fn parse_trailing_comma_tuple_type() {
        let (ast, diags) = parse_str("let p: [number, string,] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Tuple(ref elems) = ty.kind else {
            panic!("expected Tuple");
        };
        assert_eq!(elems.len(), 2);
    }

    #[test]
    fn parse_empty_tuple_type_rejected() {
        let (_ast, diags) = parse_str("let p: [] = null;");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("tuple types must have at least one element")),
            "expected empty-tuple diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn parse_labeled_tuple_drops_labels() {
        let (ast, diags) = parse_str("let p: [first: number, string] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Tuple(ref elems) = ty.kind else {
            panic!("expected Tuple, got {:?}", ty.kind);
        };
        assert_eq!(elems.len(), 2);
        assert!(
            elems
                .iter()
                .all(|e| matches!(e.kind, crate::TypeAnnotationKind::Name { .. }))
        );
    }

    #[test]
    fn parse_labeled_optional_tuple_element() {
        let (ast, diags) = parse_str("let p: [first: number, second?: string] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Tuple(elements) = &ty.kind else {
            panic!("expected tuple")
        };
        assert!(matches!(
            elements[1].kind,
            crate::TypeAnnotationKind::Optional(_)
        ));
    }

    #[test]
    fn parse_readonly_binds_to_the_postfix_type() {
        let (ast, diags) = parse_str("let p: readonly number[][] | null = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Union(ref members) = ty.kind else {
            panic!("expected Union, got {:?}", ty.kind);
        };
        let crate::TypeAnnotationKind::Readonly(ref operand) = members[0].kind else {
            panic!("expected Readonly, got {:?}", members[0].kind);
        };
        let crate::TypeAnnotationKind::Array(ref inner) = operand.kind else {
            panic!("expected Array, got {:?}", operand.kind);
        };
        assert!(matches!(inner.kind, crate::TypeAnnotationKind::Array(_)));
    }

    #[test]
    fn parse_readonly_as_a_type_name_is_not_the_operator() {
        let (ast, diags) = parse_str("let p: readonly = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Name { .. }));
    }

    #[test]
    fn parse_generic_one_arg() {
        let (ast, diags) = parse_str("let x: Foo<number> = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Name { ref name, ref args } = ty.kind else {
            panic!("expected Name, got {:?}", ty.kind);
        };
        assert_eq!(name.span, crate::Span::new(F, 7, 10).unwrap());
        assert_eq!(ty.span, crate::Span::new(F, 7, 18).unwrap());
        assert_eq!(args.len(), 1);
        assert!(matches!(
            args[0].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
    }

    #[test]
    fn parse_generic_two_args() {
        let (ast, diags) = parse_str("let m: Map<string, number> = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Name { ref args, .. } = ty.kind else {
            panic!("expected Name");
        };
        assert_eq!(args.len(), 2);
    }

    #[test]
    fn parse_generic_nested() {
        let (ast, diags) = parse_str("let b: Box<Box<T>> = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Name { ref args, .. } = ty.kind else {
            panic!("expected outer Name");
        };
        assert_eq!(args.len(), 1);
        let crate::TypeAnnotationKind::Name {
            args: ref inner, ..
        } = args[0].kind
        else {
            panic!("expected inner Name");
        };
        assert_eq!(inner.len(), 1);
    }

    #[test]
    fn parse_generic_array_postfix() {
        let (ast, diags) = parse_str("let xs: Foo<number>[] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Array(ref inner) = ty.kind else {
            panic!("expected Array");
        };
        assert!(
            matches!(inner.kind, crate::TypeAnnotationKind::Name { ref args, .. } if args.len() == 1)
        );
    }

    #[test]
    fn parse_generic_empty_diagnoses() {
        let (_ast, diags) = parse_str("let x: Foo<> = null;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Type argument list cannot be empty.")),
            "expected empty-generic-args diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn parse_generic_trailing_comma_ok() {
        let (_ast, diags) = parse_str("let x: Foo<number,> = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn parse_generic_missing_close_diagnoses() {
        let (_ast, diags) = parse_str("let x: Foo<number = null;");
        assert!(
            diags.iter().any(|d| d.message.contains("'>' expected.")),
            "expected unterminated-generic diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn parse_qualified_two_segments() {
        let (ast, diags) = parse_str("let x: Foo.Bar = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Qualified { ref path, ref args } = ty.kind else {
            panic!("expected Qualified, got {:?}", ty.kind);
        };
        assert_eq!(path.len(), 2);
        // `Foo` at 7..10, `Bar` at 11..14.
        assert_eq!(path[0].span, crate::Span::new(F, 7, 10).unwrap());
        assert_eq!(path[1].span, crate::Span::new(F, 11, 14).unwrap());
        assert!(args.is_empty());
        assert_eq!(ty.span, crate::Span::new(F, 7, 14).unwrap());
    }

    #[test]
    fn parse_qualified_three_segments() {
        let (ast, diags) = parse_str("let x: Foo.Bar.Baz = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Qualified { ref path, .. } = ty.kind else {
            panic!("expected Qualified, got {:?}", ty.kind);
        };
        assert_eq!(path.len(), 3);
    }

    #[test]
    fn parse_qualified_with_generic_args() {
        let (ast, diags) = parse_str("let x: Foo.Box<number> = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Qualified { ref path, ref args } = ty.kind else {
            panic!("expected Qualified, got {:?}", ty.kind);
        };
        assert_eq!(path.len(), 2);
        assert_eq!(args.len(), 1);
        assert!(matches!(
            args[0].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
    }

    #[test]
    fn parse_qualified_with_array_postfix() {
        let (ast, diags) = parse_str("let xs: Foo.Bar[] = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Array(ref inner) = ty.kind else {
            panic!("expected Array, got {:?}", ty.kind);
        };
        assert!(matches!(
            inner.kind,
            crate::TypeAnnotationKind::Qualified { .. }
        ));
    }

    #[test]
    fn parse_qualified_trailing_dot_diagnoses() {
        let (_ast, diags) = parse_str("let x: Foo. = null;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Identifier expected.")),
            "expected dotted-name diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn parse_qualified_void_root_rejected_dot() {
        let (ast, diags) = parse_str("function f(): void.Bar { }");
        assert!(!diags.is_empty(), "expected a diagnostic for `void.Bar`");
        let _ = ast;
    }

    fn union_members(ty: &crate::TypeAnnotation) -> &[crate::TypeAnnotation] {
        match &ty.kind {
            crate::TypeAnnotationKind::Union(members) => members,
            other => panic!("expected Union, got {other:?}"),
        }
    }

    #[test]
    fn parse_union_two_members() {
        let (ast, diags) = parse_str("let x: number | string = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let members = union_members(ty);
        assert_eq!(members.len(), 2);
        assert!(matches!(
            members[0].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
        assert_eq!(members[0].span, crate::Span::new(F, 7, 13).unwrap()); // `number`
        assert!(matches!(
            members[1].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
        assert_eq!(members[1].span, crate::Span::new(F, 16, 22).unwrap()); // `string`
        assert_eq!(ty.span, crate::Span::new(F, 7, 22).unwrap());
    }

    #[test]
    fn parse_union_three_members() {
        let (ast, diags) = parse_str("let x: A | B | C = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let members = union_members(ty);
        assert_eq!(members.len(), 3);
        for m in members {
            assert!(matches!(m.kind, crate::TypeAnnotationKind::Name { .. }));
        }
    }

    #[test]
    fn parse_union_lower_than_array() {
        let (ast, diags) = parse_str("let x: number[] | string = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let members = union_members(ty);
        assert_eq!(members.len(), 2);
        assert!(
            matches!(members[0].kind, crate::TypeAnnotationKind::Array(_)),
            "expected first member to be Array, got {:?}",
            members[0].kind
        );
        assert!(matches!(
            members[1].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
    }

    #[test]
    fn parse_union_with_null_member() {
        let (ast, diags) = parse_str("let x: number | null = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let members = union_members(ty);
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].span, crate::Span::new(F, 7, 13).unwrap()); // `number`
        assert!(matches!(
            members[1].kind,
            crate::TypeAnnotationKind::Name { .. }
        ));
        assert_eq!(members[1].span, crate::Span::new(F, 16, 20).unwrap()); // `null`
    }

    #[test]
    fn parse_union_in_function_return_type() {
        let (ast, diags) = parse_str("function f(): number | string { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function {
                ref return_type, ..
            } => {
                let return_type = return_type.as_ref().expect("plain return type");
                let members = union_members(return_type);
                assert_eq!(members.len(), 2);
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_union_in_function_param_type() {
        let (ast, diags) = parse_str("function f(x: number | string): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = single_stmt(&ast);
        match stmt.kind {
            crate::StmtKind::Function { ref params, .. } => {
                let p_ty = params[0].ty.as_ref().expect("param type");
                let members = union_members(p_ty);
                assert_eq!(members.len(), 2);
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn parse_union_in_object_field_type() {
        let (ast, diags) = parse_str("let p: { x: number | string } = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let crate::TypeAnnotationKind::Object { ref fields, .. } = ty.kind else {
            panic!("expected Object, got {:?}", ty.kind);
        };
        assert_eq!(fields.len(), 1);
        let members = union_members(&fields[0].ty);
        assert_eq!(members.len(), 2);
    }

    #[test]
    fn parse_union_leading_pipe_is_forgiven() {
        let (ast, diags) = parse_str("let x: | number | string = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        let members = union_members(ty);
        assert_eq!(members.len(), 2);
    }

    #[test]
    fn parse_union_leading_pipe_single_member_unwraps() {
        let (ast, diags) = parse_str("let x: | number = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let ty = type_of_let(single_stmt(&ast));
        assert!(matches!(ty.kind, crate::TypeAnnotationKind::Name { .. }));
    }

    #[test]
    fn parse_union_trailing_pipe_diagnoses() {
        let (_, diags) = parse_str("let x: number | = null;");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].message, "Type expected.");
    }

    #[test]
    fn snapshot_union_type_mix() {
        let (ast, diags) = parse_str("let xs: number[] | string | null = null;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn parse_object_type_duplicate_field_diagnoses() {
        let (_, diags) = parse_str("let p: { readonly x: number; x: string } = null;");
        assert!(!diags.is_empty());
        assert!(
            diags
                .iter()
                .any(|d| d.message == "Duplicate identifier 'x'."),
            "expected duplicate-field diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn snapshot_object_and_array_literals() {
        let (ast, diags) = parse_str(r#"let mix = [{ a: 1, b: "hi" }, {}];"#);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        insta::assert_debug_snapshot!(ast);
    }

    #[test]
    fn snapshot_function_with_while() {
        let source = "function loop(n: number): void {\n  while (n > 0) {\n    log(n);\n  }\n}";
        let (ast, diags) = parse_str(source);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        insta::assert_debug_snapshot!(ast);
    }

    fn parse_arrow_const(
        source: &str,
    ) -> (
        Ast,
        Vec<crate::ParamDecl>,
        Option<crate::TypeAnnotation>,
        crate::ArrowBody,
    ) {
        let (ast, diags) = parse_str(source);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert_eq!(ast.top_level.len(), 1);
        let stmt = ast.try_stmt(ast.top_level[0]).unwrap();
        let value = match &stmt.kind {
            StmtKind::Const { value, .. } => *value,
            _ => panic!("expected const declaration"),
        };
        let value = match ast.try_expr(value).unwrap().kind {
            ExprKind::FunctionExpression { function, .. } => function,
            _ => value,
        };
        let expr = ast.try_expr(value).unwrap().clone();
        let (params, return_type, body) = match expr.kind {
            ExprKind::Arrow {
                params,
                return_type,
                body,
                ..
            } => (params, return_type, body),
            other => panic!("expected Arrow, got {other:?}"),
        };
        (ast, params, return_type, body)
    }

    #[test]
    fn parses_anonymous_function_expression_as_arrow() {
        let (ast, params, return_type, body) =
            parse_arrow_const("const f = function (x: number): number { return x + 1; };");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name.name, "x");
        assert!(return_type.is_some());
        assert!(matches!(body, crate::ArrowBody::Block(_)));
        let _ = ast;
    }

    #[test]
    fn parses_function_expression_with_no_params() {
        let (_ast, params, _return_type, body) =
            parse_arrow_const("const f = function (): void {};");
        assert!(params.is_empty());
        assert!(matches!(body, crate::ArrowBody::Block(_)));
    }

    /// The named wrapper preserves its body signature.
    #[test]
    fn parses_named_function_expression_signature() {
        let (_ast, params, _return_type, _body) =
            parse_arrow_const("const f = function named(x: number): number { return x + 1; };");
        assert_eq!(params.len(), 1);
    }

    /// Self references are resolved in the function expression scope.
    #[test]
    fn accepts_a_named_function_expression_that_calls_itself() {
        let (_ast, diags) =
            parse_str("const f = function bar(x: number): number { return bar(x); };");
        assert!(diags.is_empty(), "{diags:?}");
    }

    /// A member name after `.` is never a reference to the function itself.
    #[test]
    fn accepts_a_named_function_expression_using_the_name_as_a_property() {
        let (_ast, diags) = parse_str("const f = function bar(o: O): number { return o.bar; };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// Nor is a key before `:`.
    #[test]
    fn accepts_a_named_function_expression_using_the_name_as_an_object_key() {
        let (_ast, diags) = parse_str(
            "const f = function bar(x: number): number { const o = { bar: 1 }; return o.bar + x; };",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A string that happens to spell the name is not a reference.
    #[test]
    fn accepts_a_named_function_expression_with_its_name_in_a_string() {
        let (_ast, diags) =
            parse_str("const f = function bar(x: number): string { return \"bar\"; };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A self reference in a template substitution remains a normal expression.
    #[test]
    fn accepts_a_self_call_inside_a_template_substitution() {
        let (_ast, diags) =
            parse_str("const f = function bar(x: number): string { return `${bar(0)}`; };");
        assert!(diags.is_empty(), "{diags:?}");
    }

    /// Every form a generic function literal or type takes (SUB-2137).
    #[test]
    fn accepts_generic_function_literals_and_types() {
        for source in [
            "const f = function <T>(x: T): T { return x; };",
            "const f = function named<T>(x: T): T { return x; };",
            "const f = <T,>(x: T): T => x;",
            "const f = <T extends string>(x: T): T => x;",
            "const o = { id<T>(x: T): T { return x; } };",
            "let f: <T>(x: T) => T;",
            "let o: { id<T>(x: T): T; m?<U>(): U };",
        ] {
            let (_ast, diags) = parse_str(source);
            assert!(diags.is_empty(), "{source}: {diags:?}");
        }
    }

    /// `<T>(x)` without `=>` is still an angle-bracket cast.
    #[test]
    fn angle_bracket_without_an_arrow_stays_a_cast() {
        let (ast, diags) = parse_str("const v = <number>(x);");
        assert!(diags.is_empty(), "{diags:?}");
        assert!(
            ast.expr_ids().expect("expression ids").any(|id| matches!(
                ast.try_expr(id).map(|expr| &expr.kind),
                Ok(crate::ExprKind::As { .. })
            )),
            "the angle bracket parses as a cast"
        );
    }

    #[test]
    fn accepts_this_inside_a_function_expression_in_a_class_method() {
        let (_ast, diags) = parse_str(
            "class C { x: number = 1; m(): number { \
             const f = function (this: { x: number }): number { return this.x; }; return f(); } }",
        );
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn retains_this_boundary_inside_method_shorthand() {
        let (ast, diags) = parse_str(
            "class C { x: number = 1; m(): number { \
             const o = { x: 2, g(): number { return this.x; } }; return o.g(); } }",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!((0..ast.exprs_len()).any(|index| matches!(
            ast.try_expr(crate::ExprId(index as u32)).unwrap().kind,
            ExprKind::ThisOutsideReceiver {
                in_function_declaration: false
            }
        )));
    }

    #[test]
    fn this_still_parses_in_an_ordinary_class_method() {
        let (_ast, diags) = parse_str("class C { x: number = 1; m(): number { return this.x; } }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// `function` is a valid property name; the expression form must not shadow that.
    #[test]
    fn function_keyword_still_parses_as_an_object_key() {
        let (_ast, diags) = parse_str("let o = { function: 1 };");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    fn object_literal_member_values(source: &str) -> (Ast, Vec<crate::ExprId>) {
        let (ast, diags) = parse_str(source);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = ast.try_stmt(ast.top_level[0]).unwrap();
        let value = match &stmt.kind {
            StmtKind::Const { value, .. } => *value,
            other => panic!("expected a const declaration, got {other:?}"),
        };
        let members = match &ast.try_expr(value).unwrap().kind {
            ExprKind::ObjectLiteral { members } => members
                .iter()
                .map(crate::ObjectLiteralMember::value)
                .collect::<Vec<_>>(),
            other => panic!("expected ObjectLiteral, got {other:?}"),
        };
        (ast, members)
    }

    #[test]
    fn parses_object_literal_method_shorthand_as_arrow() {
        let (ast, members) =
            object_literal_member_values("const o = { m(x: number): number { return x; } };");
        assert_eq!(members.len(), 1);
        match &ast.try_expr(members[0]).unwrap().kind {
            ExprKind::Arrow { params, body, .. } => {
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].name.name, "x");
                assert!(matches!(body, crate::ArrowBody::Block(_)));
            }
            other => panic!("expected Arrow, got {other:?}"),
        }
    }

    /// A keyword is a valid method name, just as it is a valid property name.
    #[test]
    fn parses_method_shorthand_with_a_keyword_name() {
        let (ast, members) =
            object_literal_member_values("const o = { if(x: number): number { return x; } };");
        assert!(matches!(
            ast.try_expr(members[0]).unwrap().kind,
            ExprKind::Arrow { .. }
        ));
    }

    #[test]
    fn parses_method_shorthand_alongside_plain_and_shorthand_properties() {
        let (ast, members) =
            object_literal_member_values("const o = { a: 1, m(): void {}, b: 2 };");
        assert_eq!(members.len(), 3);
        assert!(matches!(
            ast.try_expr(members[1]).unwrap().kind,
            ExprKind::Arrow { .. }
        ));
    }

    #[test]
    fn parses_bare_ident_arrow_expression_body() {
        let (_ast, params, return_type, body) = parse_arrow_const("const f = x => x + 1;");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name.name, "x");
        assert!(params[0].ty.is_none());
        assert!(return_type.is_none());
        assert!(matches!(body, crate::ArrowBody::Expr(_)));
    }

    #[test]
    fn parses_zero_param_arrow() {
        let (_ast, params, return_type, body) = parse_arrow_const("const f = () => 0;");
        assert!(params.is_empty());
        assert!(return_type.is_none());
        assert!(matches!(body, crate::ArrowBody::Expr(_)));
    }

    #[test]
    fn parses_paren_unannotated_arrow() {
        let (_ast, params, _return_type, _body) = parse_arrow_const("const f = (x) => x;");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name.name, "x");
        assert!(params[0].ty.is_none());
    }

    #[test]
    fn parses_typed_param_arrow() {
        let (_ast, params, return_type, body) =
            parse_arrow_const("const f = (x: number) => x * 2;");
        assert_eq!(params.len(), 1);
        assert!(params[0].ty.is_some());
        assert!(return_type.is_none());
        assert!(matches!(body, crate::ArrowBody::Expr(_)));
    }

    #[test]
    fn parses_typed_param_and_return_arrow() {
        let (_ast, params, return_type, body) =
            parse_arrow_const("const f = (x: number): number => x * 2;");
        assert_eq!(params.len(), 1);
        assert!(params[0].ty.is_some());
        assert!(return_type.is_some());
        assert!(matches!(body, crate::ArrowBody::Expr(_)));
    }

    #[test]
    fn parses_multi_param_unannotated_arrow() {
        let (_ast, params, _return_type, _body) = parse_arrow_const("const f = (x, y) => x + y;");
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].name.name, "x");
        assert_eq!(params[1].name.name, "y");
        assert!(params[0].ty.is_none());
        assert!(params[1].ty.is_none());
    }

    #[test]
    fn parses_multi_param_typed_arrow() {
        let (_ast, params, _return_type, _body) =
            parse_arrow_const("const f = (x: number, y: number) => x + y;");
        assert_eq!(params.len(), 2);
        assert!(params[0].ty.is_some());
        assert!(params[1].ty.is_some());
    }

    #[test]
    fn parses_block_body_arrow() {
        let (_ast, params, _return_type, body) =
            parse_arrow_const("const f = (x: number) => { return x; };");
        assert_eq!(params.len(), 1);
        assert!(matches!(body, crate::ArrowBody::Block(_)));
    }

    #[test]
    fn rejects_typed_bare_ident_arrow() {
        let (_ast, diags) = parse_str("const f = x: number => x;");
        assert!(
            !diags.is_empty(),
            "expected diagnostics for `x: number => …`",
        );
    }

    #[test]
    fn arrow_inside_call_argument_parses() {
        let (ast, diags) = parse_str("f((x: number) => x + 1, 2);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = ast.try_stmt(ast.top_level[0]).unwrap();
        let call = match &stmt.kind {
            StmtKind::Expr(eid) => ast.try_expr(*eid).unwrap(),
            _ => panic!("expected expression statement"),
        };
        let args = match &call.kind {
            ExprKind::Call { args, .. } => args.clone(),
            other => panic!("expected Call, got {other:?}"),
        };
        assert_eq!(args.len(), 2);
        assert!(matches!(
            ast.try_expr(args[0]).unwrap().kind,
            ExprKind::Arrow { .. }
        ));
    }

    #[test]
    fn function_decl_param_still_requires_annotation() {
        let (_ast, diags) = parse_str("function f(x): number { return x; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message == "Parameter 'x' implicitly has an 'any' type."),
            "expected an implicit `any` diagnostic, got {diags:?}",
        );
    }

    #[test]
    fn paren_expression_still_parses_when_no_arrow() {
        let (ast, diags) = parse_str("const a = (1 + 2);");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let stmt = ast.try_stmt(ast.top_level[0]).unwrap();
        let value = match &stmt.kind {
            StmtKind::Const { value, .. } => *value,
            _ => panic!("expected const declaration"),
        };
        assert!(matches!(
            ast.try_expr(value).unwrap().kind,
            ExprKind::Paren(_)
        ));
    }

    #[test]
    fn parse_named_import_single() {
        let (ast, diags) = parse_str("import { v4 } from \"submilli:uuid\";");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert_eq!(ast.top_level.len(), 1);
        let stmt = ast.try_stmt(ast.top_level[0]).unwrap();
        let (module, kind) = match &stmt.kind {
            StmtKind::Import { module, kind, .. } => (module, kind),
            other => panic!("expected Import, got {other:?}"),
        };
        assert_eq!(module, "submilli:uuid");
        let specs = match kind {
            ImportKind::Named(specs) => specs,
            other => panic!("expected Named, got {other:?}"),
        };
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].imported_name.name, "v4");
        assert_eq!(specs[0].local_name.name, "v4");
    }

    #[test]
    fn parse_named_import_multi_and_alias() {
        let (ast, diags) =
            parse_str("import { v4, v7 as makeId, validate } from \"submilli:uuid\";");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let specs = match &ast.try_stmt(ast.top_level[0]).unwrap().kind {
            StmtKind::Import {
                kind: ImportKind::Named(s),
                ..
            } => s.clone(),
            other => panic!("expected named import, got {other:?}"),
        };
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].imported_name.name, "v4");
        assert_eq!(specs[0].local_name.name, "v4");
        assert_eq!(specs[1].imported_name.name, "v7");
        assert_eq!(specs[1].local_name.name, "makeId");
        assert_eq!(specs[2].imported_name.name, "validate");
        assert_eq!(specs[2].local_name.name, "validate");
    }

    #[test]
    fn parse_namespace_import() {
        let (ast, diags) = parse_str("import uuid from \"submilli:uuid\";");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let kind = match &ast.try_stmt(ast.top_level[0]).unwrap().kind {
            StmtKind::Import { kind, .. } => kind.clone(),
            other => panic!("expected import, got {other:?}"),
        };
        let local = match kind {
            ImportKind::Namespace { local_name } => local_name,
            other => panic!("expected Namespace, got {other:?}"),
        };
        assert_eq!(local.name, "uuid");
    }

    #[test]
    fn parse_wildcard_namespace_import_synonym() {
        let (ast, diags) = parse_str("import * as uuid from \"submilli:uuid\";");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let kind = match &ast.try_stmt(ast.top_level[0]).unwrap().kind {
            StmtKind::Import { kind, .. } => kind.clone(),
            other => panic!("expected import, got {other:?}"),
        };
        let local = match kind {
            ImportKind::Namespace { local_name } => local_name,
            other => panic!("expected Namespace, got {other:?}"),
        };
        assert_eq!(local.name, "uuid");
    }

    #[test]
    fn parse_wildcard_namespace_import_without_as_rejected() {
        let (_ast, diags) = parse_str("import * from \"submilli:uuid\";");
        assert!(
            diags.iter().any(|d| d.message.contains("'as' expected.")),
            "expected missing-as diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_combined_namespace_and_named_import() {
        let (ast, diags) =
            parse_str("import llm, { type Model as LlmModel } from \"submilli:llm\";");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let StmtKind::Import {
            kind: ImportKind::NamespaceAndNamed { local_name, specs },
            ..
        } = &ast.try_stmt(ast.top_level[0]).unwrap().kind
        else {
            panic!("expected a combined namespace and named import");
        };
        assert_eq!(local_name.name, "llm");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].imported_name.name, "Model");
        assert_eq!(specs[0].local_name.name, "LlmModel");
    }

    #[test]
    fn parse_side_effect_import_rejected() {
        let (_ast, diags) = parse_str("import \"submilli:uuid\";");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("side-effect-only imports")),
            "expected side-effect-import diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_empty_specifier_list_rejected() {
        let (_ast, diags) = parse_str("import {} from \"submilli:uuid\";");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("empty import specifier list")),
            "expected empty-specifier diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_import_inside_function_body_rejected() {
        let (_ast, diags) =
            parse_str("function main(): void { import { v4 } from \"submilli:uuid\"; }");
        assert!(
            diags.iter().any(|d| d.message.contains(
                "An import declaration can only be used at the top level of a namespace or module."
            )),
            "expected top-level diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_missing_from_rejected() {
        let (_ast, diags) = parse_str("import { v4 } \"submilli:uuid\";");
        assert!(
            diags.iter().any(|d| d.message.contains("'from' expected.")),
            "expected missing-from diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_missing_module_specifier_rejected() {
        let (_ast, diags) = parse_str("import { v4 } from;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("String literal expected.")),
            "expected missing-module diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_export_function_marks_exported() {
        // `export function main() {}` parses to a single function declaration in
        // `top_level`, plus an `exported_decls` entry pointing at it.
        let (ast, diags) = parse_str("export function main(): void {}");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        assert!(
            matches!(stmt.kind, crate::StmtKind::Function { .. }),
            "expected Function decl, got {:?}",
            stmt.kind,
        );
        assert_eq!(ast.exported_decls.len(), 1, "one exported decl");
        assert_eq!(ast.exported_decls[0].stmt, ast.top_level[0]);
    }

    #[test]
    fn parse_export_const_type_interface_enum_are_marked() {
        for src in [
            "export const X: number = 1;",
            "export type Id = string;",
            "export interface P { x: number; }",
            "export enum E { A, B }",
        ] {
            let (ast, diags) = parse_str(src);
            assert!(diags.is_empty(), "unexpected diags for {src:?}: {diags:?}");
            assert_eq!(ast.top_level.len(), 1, "one decl for {src:?}");
            assert_eq!(ast.exported_decls.len(), 1, "one exported decl for {src:?}");
        }
    }

    #[test]
    fn parse_export_default_is_rejected_with_focused_message() {
        let (_ast, diags) = parse_str("export default function main(): void {}");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("`export default` is not supported")),
            "expected focused export-default diagnostic, got: {diags:?}",
        );
        assert!(
            !diags.iter().any(|d| d.message == "';' expected."),
            "the spurious missing-semicolon error must be gone: {diags:?}",
        );
    }

    #[test]
    fn parse_export_list_parses_as_export_from() {
        // Form 2 (`export { x };`, no `from`) now parses cleanly — the
        // single-file gating happens in the typechecker, not the parser.
        let (ast, diags) = parse_str("function main(): void {}\nexport { main };");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(ast.top_level.len(), 2, "function + export-from");
        let export = ast.try_stmt(ast.top_level[1]).unwrap();
        let crate::StmtKind::ExportFrom { specs, source, .. } = &export.kind else {
            panic!("expected ExportFrom, got {:?}", export.kind);
        };
        assert!(source.is_none(), "bare `export {{ x }}` has no source");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].imported_name.name, "main");
        assert_eq!(specs[0].local_name.name, "main");
    }

    #[test]
    fn parse_export_from_with_source_and_alias_parses() {
        let (ast, diags) = parse_str("export { foo, bar as baz } from \"./util\";");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let export = ast.try_stmt(ast.top_level[0]).unwrap();
        let crate::StmtKind::ExportFrom { specs, source, .. } = &export.kind else {
            panic!("expected ExportFrom, got {:?}", export.kind);
        };
        let Some((module, _)) = source else {
            panic!("expected a `from` source");
        };
        assert_eq!(module, "./util");
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[1].imported_name.name, "bar");
        assert_eq!(specs[1].local_name.name, "baz");
    }

    #[test]
    fn parse_export_inside_function_body_rejected() {
        let (_ast, diags) = parse_str("function main(): void { export const X: number = 1; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Modifiers cannot appear here.")),
            "expected top-level diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_throw_with_expression() {
        let (ast, diags) = parse_str(r#"throw new Error("oops");"#);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Throw { value } = stmt.kind else {
            panic!("expected Throw, got {:?}", stmt.kind);
        };
        assert!(matches!(
            ast.try_expr(value).unwrap().kind,
            crate::ExprKind::New { .. }
        ));
    }

    #[test]
    fn parse_new_with_dotted_callee() {
        let (ast, diags) = parse_str("new Temporal.Duration({});");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::StmtKind::Expr(expr_id) = single_stmt(&ast).kind else {
            panic!("expected expression statement");
        };
        let crate::ExprKind::New { callee, .. } = &ast.try_expr(expr_id).unwrap().kind else {
            panic!("expected New");
        };
        let crate::ExprKind::FieldAccess { name, .. } = &ast.try_expr(*callee).unwrap().kind else {
            panic!("expected FieldAccess callee");
        };
        assert_eq!(name.name, "Duration");
    }

    #[test]
    fn parse_new_with_three_level_dotted_callee() {
        let (ast, diags) = parse_str("new Foo.Bar.Baz();");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::StmtKind::Expr(expr_id) = single_stmt(&ast).kind else {
            panic!("expected expression statement");
        };
        let crate::ExprKind::New { callee, .. } = &ast.try_expr(expr_id).unwrap().kind else {
            panic!("expected New");
        };
        let crate::ExprKind::FieldAccess { receiver, name } = &ast.try_expr(*callee).unwrap().kind
        else {
            panic!("expected outer FieldAccess");
        };
        assert_eq!(name.name, "Baz");
        let crate::ExprKind::FieldAccess { name: mid_name, .. } =
            &ast.try_expr(*receiver).unwrap().kind
        else {
            panic!("expected inner FieldAccess");
        };
        assert_eq!(mid_name.name, "Bar");
    }

    #[test]
    fn parse_new_with_trailing_dot_diagnoses() {
        let (_ast, diags) = parse_str("new Foo.;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Identifier expected.")),
            "expected trailing-dot diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn throw_without_expression_diagnoses() {
        let (_ast, diags) = parse_str("throw;");
        assert!(
            diags.iter().any(|d| d.message == "Expression expected."),
            "expected bare-throw diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_try_catch() {
        let (ast, diags) = parse_str("try { } catch (e: Error) { }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Try {
            body,
            ref catches,
            ref finally,
        } = stmt.kind
        else {
            panic!("expected Try, got {:?}", stmt.kind);
        };
        assert!(matches!(
            ast.try_stmt(body).unwrap().kind,
            crate::StmtKind::Block(ref v) if v.is_empty()
        ));
        let [clause] = catches.as_slice() else {
            panic!("expected one catch clause, got {catches:?}");
        };
        assert_eq!(clause.binding.name, "e");
        assert!(clause.ty.is_some());
        assert!(finally.is_none());
    }

    #[test]
    fn parse_try_finally() {
        let (ast, diags) = parse_str("try { } finally { }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Try {
            ref catches,
            ref finally,
            ..
        } = stmt.kind
        else {
            panic!("expected Try");
        };
        assert!(catches.is_empty());
        let finally_id = finally.expect("finally block");
        assert!(matches!(
            ast.try_stmt(finally_id).unwrap().kind,
            crate::StmtKind::Block(_)
        ));
    }

    #[test]
    fn parse_try_catch_finally() {
        let (ast, diags) = parse_str("try { } catch (e: Error) { } finally { }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Try {
            ref catches,
            ref finally,
            ..
        } = stmt.kind
        else {
            panic!("expected Try");
        };
        assert_eq!(catches.len(), 1);
        assert!(finally.is_some());
    }

    #[test]
    fn bare_try_diagnoses() {
        let (_ast, diags) = parse_str("try { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message == "'catch' or 'finally' expected."),
            "expected bare-try diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parse_untyped_catch() {
        let (ast, diags) = parse_str("try { } catch (e) { }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Try {
            ref catches,
            ref finally,
            ..
        } = stmt.kind
        else {
            panic!("expected Try");
        };
        let [clause] = catches.as_slice() else {
            panic!("expected one catch clause, got {catches:?}");
        };
        assert_eq!(clause.binding.name, "e");
        assert!(clause.ty.is_none());
        assert!(finally.is_none());
    }

    #[test]
    fn parse_multiple_catch_clauses() {
        let (ast, diags) = parse_str("try { } catch (e: HttpError) { } catch (f) { }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let stmt = single_stmt(&ast);
        let crate::StmtKind::Try {
            ref catches,
            ref finally,
            ..
        } = stmt.kind
        else {
            panic!("expected Try");
        };
        let [first, second] = catches.as_slice() else {
            panic!("expected two catch clauses, got {catches:?}");
        };
        assert_eq!(first.binding.name, "e");
        assert!(first.ty.is_some());
        assert_eq!(second.binding.name, "f");
        assert!(second.ty.is_none());
        assert!(finally.is_none());
    }

    #[test]
    fn catch_after_finally_diagnoses() {
        let (_ast, diags) = parse_str("try { } finally { } catch (e: Error) { }");
        assert!(
            !diags.is_empty(),
            "expected diagnostic for catch-after-finally"
        );
    }

    #[test]
    fn catch_missing_open_paren_diagnoses() {
        let (_ast, diags) = parse_str("try { } catch e: Error) { }");
        assert!(
            diags.iter().any(|d| d.message == "'(' expected."),
            "expected open-paren diagnostic, got: {diags:?}",
        );
    }

    fn class_members(ast: &Ast) -> &[crate::ClassMember] {
        match &single_stmt(ast).kind {
            StmtKind::ClassDecl { members, .. } => members,
            other => panic!("expected ClassDecl, got {other:?}"),
        }
    }

    #[test]
    fn parse_animal_class() {
        let src = r#"
class Animal {
  name: string;
  private sound: string;
  readonly species: string;

  constructor(name: string, sound: string, species: string) {
    this.name = name;
    this.sound = sound;
    this.species = species;
  }

  speak(): string {
    return this.name + " says " + this.sound;
  }
}
"#;
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let StmtKind::ClassDecl {
            name,
            generics,
            extends,
            implements,
            members,
            ..
        } = &single_stmt(&ast).kind
        else {
            panic!("expected ClassDecl");
        };
        assert_eq!(name.name, "Animal");
        assert!(generics.is_empty());
        assert!(extends.is_none());
        assert!(implements.is_empty());
        assert_eq!(members.len(), 5);

        let crate::ClassMember::Field {
            name, modifiers, ..
        } = &members[0]
        else {
            panic!("member 0 should be a field");
        };
        assert_eq!(name.name, "name");
        assert_eq!(modifiers.visibility, crate::Visibility::Public);
        assert!(modifiers.readonly.is_none());

        let crate::ClassMember::Field { modifiers, .. } = &members[1] else {
            panic!("member 1 should be a field");
        };
        assert_eq!(modifiers.visibility, crate::Visibility::Private);

        let crate::ClassMember::Field { modifiers, .. } = &members[2] else {
            panic!("member 2 should be a field");
        };
        assert!(modifiers.readonly.is_some());
        assert_eq!(modifiers.visibility, crate::Visibility::Public);

        assert!(matches!(
            &members[3],
            crate::ClassMember::Constructor { .. }
        ));

        let crate::ClassMember::Method { name, .. } = &members[4] else {
            panic!("member 4 should be a method");
        };
        assert_eq!(name.name, "speak");
    }

    #[test]
    fn parse_dog_class_extends_super_and_void_method() {
        let src = r#"
class Dog extends Animal {
  private tricks: string[];

  constructor(name: string) {
    super(name, "woof", "canis familiaris");
    this.tricks = [];
  }

  learn(trick: string): void {
    this.tricks.push(trick);
  }
}
"#;
        let (ast, diags) = parse_str(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let StmtKind::ClassDecl {
            extends, members, ..
        } = &single_stmt(&ast).kind
        else {
            panic!("expected ClassDecl");
        };
        assert!(extends.is_some(), "Dog should extend Animal");
        assert_eq!(members.len(), 3);
        assert!(matches!(&members[0], crate::ClassMember::Field { .. }));
        assert!(matches!(
            &members[1],
            crate::ClassMember::Constructor { .. }
        ));
        assert!(matches!(&members[2], crate::ClassMember::Method { .. }));
    }

    #[test]
    fn parse_class_implements_list() {
        let (ast, diags) = parse_str("class C implements I, J { run(): void {} }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let StmtKind::ClassDecl { implements, .. } = &single_stmt(&ast).kind else {
            panic!("expected ClassDecl");
        };
        assert_eq!(implements.len(), 2);
    }

    #[test]
    fn parse_class_extends_and_implements() {
        let (ast, diags) = parse_str("class C extends B implements I { run(): void {} }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let StmtKind::ClassDecl {
            extends,
            implements,
            ..
        } = &single_stmt(&ast).kind
        else {
            panic!("expected ClassDecl");
        };
        assert!(extends.is_some());
        assert_eq!(implements.len(), 1);
    }

    #[test]
    fn parse_class_generics_optional_field_and_initializer() {
        let (ast, diags) = parse_str("class Box<T> { value?: T; items: T[] = []; }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let StmtKind::ClassDecl {
            generics, members, ..
        } = &single_stmt(&ast).kind
        else {
            panic!("expected ClassDecl");
        };
        assert_eq!(generics.len(), 1);
        assert_eq!(generics[0].name, "T");

        let crate::ClassMember::Field {
            optional,
            initializer,
            ..
        } = &members[0]
        else {
            panic!("member 0 should be a field");
        };
        assert!(*optional);
        assert!(initializer.is_none());

        let crate::ClassMember::Field { initializer, .. } = &members[1] else {
            panic!("member 1 should be a field");
        };
        assert!(initializer.is_some());
    }

    #[test]
    fn export_class_is_marked() {
        let (ast, diags) = parse_str("export class Foo {}");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(ast.top_level.len(), 1);
        assert_eq!(ast.exported_decls.len(), 1);
        assert!(matches!(
            &single_stmt(&ast).kind,
            StmtKind::ClassDecl { .. }
        ));
    }

    #[test]
    fn parameterless_index_signature_is_reported_from_its_member_start() {
        for (source, expected) in [
            ("interface P { readonly []: number }", "readonly []"),
            ("let p: { readonly []: number } = {};", "readonly []"),
            ("let q: { []: number } = {};", "[]"),
        ] {
            let (_ast, diags) = parse_str(source);
            let diag = diags
                .iter()
                .find(|d| d.message.contains("must have exactly one parameter"))
                .unwrap_or_else(|| panic!("no diagnostic for {source}"));
            let reported = &source[diag.span.start as usize..diag.span.end as usize];
            assert_eq!(reported, expected, "{source}");
        }
    }

    #[test]
    fn unterminated_object_type_expects_closing_brace() {
        let (_ast, diags) = parse_str("let p: { a: number\n");
        assert!(
            diags.iter().any(|d| d.message == "'}' expected."),
            "{diags:?}"
        );
    }

    #[test]
    fn conflicting_visibility_modifiers_diagnose() {
        let (_ast, diags) = parse_str("class C { public private x: number; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Accessibility modifier already seen.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn duplicate_readonly_modifier_diagnoses() {
        let (_ast, diags) = parse_str("class C { readonly readonly x: number; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'readonly' modifier already seen.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn field_named_like_a_modifier_is_allowed() {
        let (ast, diags) = parse_str("class C { private: number; }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::ClassMember::Field {
            name, modifiers, ..
        } = &class_members(&ast)[0]
        else {
            panic!("expected a field");
        };
        assert_eq!(name.name, "private");
        assert_eq!(modifiers.visibility, crate::Visibility::Public);
    }

    #[test]
    fn method_named_get_is_allowed() {
        let (ast, diags) = parse_str("class C { get(): number { return 1; } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::ClassMember::Method { name, .. } = &class_members(&ast)[0] else {
            panic!("expected a method");
        };
        assert_eq!(name.name, "get");
    }

    #[test]
    fn static_method_parses() {
        let (ast, diags) = parse_str("class C { static f(): number { return 1; } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::ClassMember::Method {
            name, modifiers, ..
        } = &class_members(&ast)[0]
        else {
            panic!("expected a method");
        };
        assert_eq!(name.name, "f");
        assert!(modifiers.static_span.is_some());
    }

    #[test]
    fn static_readonly_field_parses() {
        let (ast, diags) = parse_str("class C { static readonly x: number = 1; }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::ClassMember::Field {
            name,
            modifiers,
            initializer,
            ..
        } = &class_members(&ast)[0]
        else {
            panic!("expected a field");
        };
        assert_eq!(name.name, "x");
        assert!(modifiers.static_span.is_some());
        assert!(modifiers.readonly.is_some());
        assert!(initializer.is_some());
    }

    #[test]
    fn private_static_method_parses() {
        let (ast, diags) = parse_str("class C { private static f(): void {} }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::ClassMember::Method { modifiers, .. } = &class_members(&ast)[0] else {
            panic!("expected a method");
        };
        assert_eq!(modifiers.visibility, crate::Visibility::Private);
        assert!(modifiers.static_span.is_some());
    }

    #[test]
    fn method_named_static_is_allowed() {
        let (ast, diags) = parse_str("class C { static(): number { return 1; } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let crate::ClassMember::Method {
            name, modifiers, ..
        } = &class_members(&ast)[0]
        else {
            panic!("expected a method");
        };
        assert_eq!(name.name, "static");
        assert!(modifiers.static_span.is_none());
    }

    #[test]
    fn visibility_after_static_diagnoses() {
        let (_ast, diags) = parse_str("class C { static private f(): void {} }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("'private' modifier must precede 'static' modifier.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn duplicate_static_modifier_diagnoses() {
        let (_ast, diags) = parse_str("class C { static static f(): void {} }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'static' modifier already seen.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn static_accessor_is_rejected() {
        let (_ast, diags) = parse_str("class C { static get x(): number { return 1; } }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("static accessors are not supported")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn static_constructor_is_rejected() {
        let (_ast, diags) = parse_str("class C { static constructor() {} }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("'static' modifier cannot appear on a constructor declaration.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn optional_static_field_is_rejected() {
        let (_ast, diags) = parse_str("class C { static x?: number; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("a static field cannot be optional")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn async_function_names_the_synchronous_rewrite() {
        let (_ast, diags) = parse_str(
            "async function main(): Promise<string> {\n  const x = await f();\n  return x;\n}",
        );
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "`async` functions are not supported",
                "`await` is not supported"
            ],
            "{diags:?}"
        );
        assert_eq!(
            diags[0].help,
            [
                "calls return their value directly: remove `async`, write the return type `T` \
              instead of `Promise<T>`, and drop `await`"
            ]
        );
        assert_eq!(
            diags[1].help,
            ["calls return their value directly: remove `await`"]
        );
    }

    #[test]
    fn async_is_rejected_on_every_function_form() {
        for source in [
            "export async function f(): void {}",
            "const f = async (): void => {};",
            "const f = async x => x;",
            "const f = async function (): void {};",
            "class C { async run(): void {} }",
            "class C { static async run(): void {} }",
        ] {
            let (_ast, diags) = parse_str(source);
            assert_eq!(
                diags.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
                ["`async` functions are not supported"],
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn await_before_a_template_is_reported() {
        for source in ["const a = await `hi`;", "const a = await `a${1}b`;"] {
            let (_ast, diags) = parse_str(source);
            let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
            assert_eq!(
                messages,
                ["`await` is not supported"],
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn async_and_await_stay_ordinary_names() {
        for source in [
            "const async = 1; const y = async + 1;",
            "function async(n: number): number { return n; } async(1);",
            "const await = 2; const z = await * 2;",
            "const await = (n: number): number => n; const a = await(1);",
            "const await = [1, 2]; const b = await[0];",
            "const async = { k: 1 }; const c = \"k\" in async; const d = async in ({ o: 1 });",
            "const async: unknown = 1; const n = async as (number);",
            "const await: unknown = 1; const m = await as number;",
            "const await = 1; const t = `${await}`;",
            "class C { async(): void {} async: number = 1; }",
        ] {
            let (_ast, diags) = parse_str(source);
            assert!(diags.is_empty(), "{source}: {diags:?}");
        }
    }

    #[test]
    fn an_async_object_literal_method_names_the_rewrite_once() {
        assert_eq!(
            crate::typechecker::rules::test_util::compile_messages(
                "function main(): string {\n  const o = { async run(): string { return \"a\"; } };\n  return o.run();\n}\n"
            ),
            ["`async` functions are not supported"]
        );
        let (_ast, diags) = parse_str("const o = { async run(): string { return \"a\"; } };");
        assert_eq!(
            diags[0].help,
            [
                "calls return their value directly: remove `async`, write the return type `T` \
              instead of `Promise<T>`, and drop `await`"
            ]
        );
    }

    #[test]
    fn await_in_an_async_object_literal_method_is_reported_too() {
        let (_ast, diags) =
            parse_str("const o = { async run(): string { const x = await f(); return x; } };");
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "`async` functions are not supported",
                "`await` is not supported"
            ],
            "{diags:?}"
        );
    }

    #[test]
    fn every_async_member_form_reports_async() {
        for source in [
            "const o = { async *run(): void {} };",
            "class C { async *run(): void {} }",
            "const o = { async [k](): void {} };",
            "const o = { async in(): void {} };",
            "class C { async as(): void {} }",
        ] {
            let (_ast, diags) = parse_str(source);
            assert_eq!(
                diags[0].message, "`async` functions are not supported",
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn async_string_key_methods_report_only_async() {
        for source in [
            "const o = { async \"s\"(): string { return \"a\"; } };",
            "class C { async \"s\"(): string { return \"a\"; } }",
        ] {
            let (_ast, diags) = parse_str(source);
            assert_eq!(
                diags.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
                ["`async` functions are not supported"],
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn async_before_a_line_break_is_a_member_of_its_own() {
        for source in [
            "class C {\n  async\n  run(): void {}\n}",
            "const o = { async\n run(): void {} };",
        ] {
            let (_ast, diags) = parse_str(source);
            assert!(
                diags
                    .iter()
                    .all(|d| d.message != "`async` functions are not supported"),
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn async_stays_an_object_literal_key() {
        let messages = crate::typechecker::rules::test_util::compile_messages(
            "function main(): number {\n  const async = 2;\n  const a = { async: 1 };\n  const b = { async };\n  const c = { async(): number { return 3; } };\n  const d = { async, e: async * 2 };\n  return a.async + b.async + c.async() + d.e;\n}\n",
        );
        assert!(messages.is_empty(), "{messages:?}");
    }

    #[test]
    fn for_await_names_the_rewrite_once() {
        assert_eq!(
            crate::typechecker::rules::test_util::compile_messages(
                "import * as fs from \"submilli:fs\";\nfunction main(): string {\n  for await (const e of fs.list(\".\", { recursive: false })) { }\n  return \"x\";\n}\n"
            ),
            ["`for await` is not supported"]
        );
        let (ast, diags) = parse_str("for await (const e of [1]) { }");
        assert_eq!(
            diags[0].help,
            ["calls return their values directly: remove `await` and write `for (const e of …)`"]
        );
        assert_eq!(ast.top_level.len(), 1, "the loop is still read");
    }

    #[test]
    fn a_broken_switch_leaves_later_declarations_at_the_top_level() {
        assert_eq!(
            crate::typechecker::rules::test_util::compile_messages(
                "function g(): void { switch (1) { case 1 } }\nclass C {}\nfunction main() { return \"x\"; }\n"
            ),
            [
                "':' expected.",
                "Expression expected.",
                "expected `:` and return type"
            ]
        );
    }

    #[test]
    fn every_switch_arm_error_restores_the_nesting() {
        for switch in [
            "switch (1) { case 1 }",
            "switch (1) { case : break; }",
            "switch (1) { default: break; default: break; }",
            "switch (1) { default }",
            "switch (1) { x; }",
            "switch (1) { case 1: }",
        ] {
            let source = format!("function g(): void {{ {switch} }}\nclass C {{}}\n");
            let (_ast, diags) = parse_str(&source);
            assert!(
                diags.iter().all(|d| !d.message.contains("top level")),
                "{switch}: {diags:?}"
            );
        }
    }

    #[test]
    fn protected_member_is_rejected() {
        let (_ast, diags) = parse_str("class C { protected x: number; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("`protected` is not supported")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn abstract_member_is_rejected() {
        let (_ast, diags) = parse_str("class C { abstract run(): void; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("abstract classes are not supported")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn getter_parses_as_accessor() {
        let (ast, diags) = parse_str("class C { get value(): number { return 1; } }");
        assert!(diags.is_empty(), "got: {diags:?}");
        let crate::ClassMember::Accessor { kind, name, .. } = &class_members(&ast)[0] else {
            panic!("expected an accessor member");
        };
        assert_eq!(*kind, crate::AccessorKind::Get);
        assert_eq!(name.name, "value");
    }

    #[test]
    fn getter_without_return_type_is_rejected() {
        let (ast, diags) = parse_str("class C { get value() { return 1; } }");
        assert_eq!(diags.len(), 1, "got: {diags:?}");
        assert_eq!(diags[0].message, "expected `:` and return type");
        assert_eq!(diags[0].help, vec!["get name(): T { … }".to_string()]);
        assert!(
            matches!(
                &class_members(&ast)[0],
                crate::ClassMember::Accessor {
                    return_type: None,
                    ..
                }
            ),
            "the getter is still recovered as a member"
        );
    }

    #[test]
    fn setter_parses_as_accessor() {
        let (ast, diags) = parse_str("class C { set value(v: number) {} }");
        assert!(diags.is_empty(), "got: {diags:?}");
        let crate::ClassMember::Accessor { kind, param, .. } = &class_members(&ast)[0] else {
            panic!("expected an accessor member");
        };
        assert_eq!(*kind, crate::AccessorKind::Set);
        assert!(param.is_some(), "setter should have a parameter");
    }

    #[test]
    fn param_property_modifier_outside_constructor_is_rejected() {
        let (_ast, diags) = parse_str("function f(public x: number): void {}");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("A parameter property is only allowed in a constructor implementation.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn constructor_return_type_is_rejected() {
        let (_ast, diags) = parse_str("class C { constructor(): void {} }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Type annotation cannot appear on a constructor declaration.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn field_initializer_without_type_is_rejected() {
        let (_ast, diags) = parse_str("class C { x = 1; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("class fields require a type annotation")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn this_outside_method_is_left_to_typechecker() {
        let (_ast, diags) = parse_str("function f(): string { return this.name; }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    #[test]
    fn super_outside_method_is_rejected() {
        let (_ast, diags) = parse_str("function f(): void { super(1); }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("'super' can only be referenced in members of derived classes or object literal expressions.")),
            "got: {diags:?}",
        );
    }

    #[test]
    fn this_inside_method_is_accepted_by_parser() {
        let (_ast, diags) = parse_str("class C { x: number; read(): number { return this.x; } }");
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }
    #[test]
    fn parse_void_expression_preserves_operand_and_precedence() {
        let (ast, diags) = parse_str("void effect() === undefined;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let expression = expr_of_single_stmt(&ast);
        let crate::ExprKind::Binary { lhs, rhs, .. } = expression.kind else {
            panic!("expected equality")
        };
        let crate::ExprKind::Void { operand } = ast.try_expr(lhs).unwrap().kind else {
            panic!("expected void")
        };
        assert!(matches!(
            ast.try_expr(operand).unwrap().kind,
            crate::ExprKind::Call { .. }
        ));
        assert!(matches!(
            ast.try_expr(rhs).unwrap().kind,
            crate::ExprKind::Identifier(_)
        ));
    }

    #[test]
    fn parse_void_newline_and_object_operands() {
        for source in [
            "void\n0;",
            "void { value: 1 };",
            "void\n{ value: 1 };",
            "void /x/;",
            "void void 0;",
        ] {
            let (_, diags) = parse_str(source);
            assert!(diags.is_empty(), "{source}: {diags:?}");
        }
        let (_, diags) = parse_str("void; 0;");
        assert!(
            !diags.is_empty(),
            "an explicit semicolon cannot split void from its operand"
        );
    }

    #[test]
    fn parse_optional_parameters_and_defaults_in_callable_forms() {
        for source in [
            "function f(x = 1): number { return x; }",
            "function f(x: number = 1, y: number): number { return y; }",
            "function f({ x } = { x: 1 }): number { return x; }",
            "const f = (x?: number) => x;",
            "const f = (x: number = effect()) => x;",
            "const f = function(x: number = effect()) { return x; };",
            "const f = { m(x: number = effect()): number { return x; } };",
            "const f = ([x = 1]: number[] = values) => x;",
            "let f: (x?: number, ...rest: string[]) => void = value;",
            "let f: { method?(x?: number): void } = value;",
            "function f(x: number = 1, y?: number): void {}",
        ] {
            let (_, diags) = parse_str(source);
            assert!(diags.is_empty(), "{source}: {diags:?}");
        }
    }

    #[test]
    fn parse_invalid_optional_parameters() {
        for source in [
            "function f(x?: number, y: number): void {}",
            "const f = (x?: number, y: number) => y;",
            "let f: (x?: number, y: number) => void = value;",
            "function f(...x?: number[]): void {}",
            "function f(x?: number = 1): void {}",
            "const f = (x?: number = 1) => x;",
            "function f({x}?: T): void {}",
        ] {
            let (_, diags) = parse_str(source);
            assert!(!diags.is_empty(), "expected diagnostic for {source}");
        }
    }

    #[test]
    fn parse_optional_tuple_forms_and_order() {
        for source in [
            "let x: [number, string?] = value;",
            "let x: [x?: number, y?: string] = value;",
            "let x: readonly [(number | null)?, string?] = value;",
        ] {
            let (_, diags) = parse_str(source);
            assert!(diags.is_empty(), "{source}: {diags:?}");
        }
        for source in [
            "let x: [number?, string] = value;",
            "let x: [x: number?] = value;",
        ] {
            let (_, diags) = parse_str(source);
            assert!(!diags.is_empty(), "expected diagnostic for {source}");
        }
    }

    #[test]
    fn parse_array_pattern_defaults_preserve_holes() {
        let (ast, diags) = parse_str("const [, a = effect(), b] = values;");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let crate::StmtKind::ConstPattern { ref binding, .. } = single_stmt(&ast).kind else {
            panic!("expected pattern")
        };
        let crate::Binding::Array {
            elems, defaults, ..
        } = binding
        else {
            panic!("expected array")
        };
        assert_eq!(elems.len(), 3);
        assert_eq!(defaults.len(), elems.len());
        assert!(elems[0].is_none());
        assert!(defaults[0].is_none());
        assert!(defaults[1].is_some());
        assert!(defaults[2].is_none());
    }

    #[test]
    fn parse_optional_class_method_forms() {
        let (ast, diags) =
            parse_str("class C { declared?(x?: number): void; implemented?(): void\n{} }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let members = class_members(&ast);
        assert!(matches!(
            &members[0],
            crate::ClassMember::Field {
                optional: true,
                initializer: None,
                ty: crate::TypeAnnotation {
                    kind: crate::TypeAnnotationKind::Function { .. },
                    ..
                },
                ..
            }
        ));
        assert!(matches!(
            &members[1],
            crate::ClassMember::Method { optional: true, .. }
        ));
    }
    #[test]
    fn defaults_retain_their_callable_receiver_scope() {
        for source in [
            "class C { value: number = 1; method(value: number = this.value): number { return value; } }",
            "class C { constructor(value: number = this.value) {} value: number = 1; }",
            "const f = function(this: { value: number }, value: number = this.value): number { return value; };",
        ] {
            let (ast, diagnostics) = parse_str(source);
            assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
            assert!(
                ast.source_expressions()
                    .iter()
                    .any(|expr| matches!(expr.kind, ExprKind::This))
            );
            assert!(
                !ast.source_expressions()
                    .iter()
                    .any(|expr| matches!(expr.kind, ExprKind::ThisOutsideReceiver { .. }))
            );
        }
    }
}
