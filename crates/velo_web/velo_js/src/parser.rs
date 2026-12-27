//! Pratt / recursive-descent ECMAScript parser producing `Vec<Stmt>`.

use crate::ast::{
    ArrayElem, AssignOp, BinOp, BindingKind, CallArg, ClassMethod, Expr, ImportClause, LogicalOp,
    ObjEntry, ObjKey, ObjPatProp, Param, Pattern, PatternWithDefault, Stmt, UnaryOp,
};
use crate::lexer::{LexError, Tok, Token, tokenize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("lex error: {0}")]
    Lex(#[from] LexError),
    #[error("unexpected token `{found:?}` at offset {pos} (expected {expected})")]
    Unexpected {
        expected: &'static str,
        found: Tok,
        pos: usize,
    },
    #[error("invalid assignment target at offset {0}")]
    InvalidAssignTarget(usize),
}

/// Parses JavaScript source code into a list of top-level statements.
pub fn parse_script(src: &str) -> Result<Vec<Stmt>, ParseError> {
    let tokens = tokenize(src)?;
    let mut parser = Parser { tokens, pos: 0 };
    parser.parse_program()
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| &self.tokens[self.tokens.len() - 1])
    }

    fn peek_kind(&self) -> &Tok {
        &self.peek().kind
    }

    fn peek_at(&self, offset: usize) -> &Tok {
        self.tokens
            .get(self.pos + offset)
            .map_or(&Tok::Eof, |t| &t.kind)
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, expected: &Tok) -> bool {
        if self.peek_kind() == expected {
            let _ = self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Tok, label: &'static str) -> Result<Token, ParseError> {
        if self.peek_kind() == expected {
            Ok(self.bump())
        } else {
            let t = self.peek();
            Err(ParseError::Unexpected {
                expected: label,
                found: t.kind.clone(),
                pos: t.pos,
            })
        }
    }

    fn expect_ident(&mut self) -> Result<String, ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::Ident(s) => Ok(s),
            Tok::KwAsync => Ok(String::from("async")),
            Tok::KwFrom => Ok(String::from("from")),
            Tok::KwAs => Ok(String::from("as")),
            other => Err(ParseError::Unexpected {
                expected: "identifier",
                found: other,
                pos: t.pos,
            }),
        }
    }

    fn expect_prop_name(&mut self) -> Result<String, ParseError> {
        let t = self.bump();
        let name = match t.kind {
            Tok::Ident(s) | Tok::Str(s) => s,
            Tok::Num(n) => n.to_string(),
            Tok::KwOf => String::from("of"),
            Tok::KwIn => String::from("in"),
            Tok::KwStatic => String::from("static"),
            Tok::KwDelete => String::from("delete"),
            Tok::KwNew => String::from("new"),
            Tok::KwReturn => String::from("return"),
            Tok::KwIf => String::from("if"),
            Tok::KwElse => String::from("else"),
            Tok::KwFor => String::from("for"),
            Tok::KwWhile => String::from("while"),
            Tok::KwClass => String::from("class"),
            Tok::KwTry => String::from("try"),
            Tok::KwCatch => String::from("catch"),
            Tok::KwFinally => String::from("finally"),
            Tok::KwThrow => String::from("throw"),
            Tok::KwFunction => String::from("function"),
            Tok::KwNull => String::from("null"),
            Tok::KwTrue => String::from("true"),
            Tok::KwFalse => String::from("false"),
            Tok::KwUndefined => String::from("undefined"),
            Tok::KwThis => String::from("this"),
            Tok::KwSuper => String::from("super"),
            Tok::KwTypeof => String::from("typeof"),
            Tok::KwVar => String::from("var"),
            Tok::KwLet => String::from("let"),
            Tok::KwConst => String::from("const"),
            Tok::KwBreak => String::from("break"),
            Tok::KwContinue => String::from("continue"),
            Tok::KwExtends => String::from("extends"),
            Tok::KwVoid => String::from("void"),
            Tok::KwInstanceof => String::from("instanceof"),
            Tok::KwAsync => String::from("async"),
            Tok::KwAwait => String::from("await"),
            Tok::KwImport => String::from("import"),
            Tok::KwExport => String::from("export"),
            Tok::KwFrom => String::from("from"),
            Tok::KwAs => String::from("as"),
            Tok::KwDefault => String::from("default"),
            other => {
                return Err(ParseError::Unexpected {
                    expected: "property name",
                    found: other,
                    pos: t.pos,
                });
            }
        };
        Ok(name)
    }

    fn eat_semi(&mut self) {
        let _ = self.eat(&Tok::Semi);
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, ParseError> {
        let mut stmts = Vec::new();
        while self.peek_kind() != &Tok::Eof {
            stmts.push(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        match self.peek_kind() {
            Tok::Semi => {
                let _ = self.bump();
                Ok(Stmt::Empty)
            }
            Tok::LBrace => Ok(Stmt::Block(self.parse_block_stmts()?)),
            Tok::KwVar => {
                let _ = self.bump();
                self.parse_var_decl(BindingKind::Var, true)
            }
            Tok::KwLet => {
                let _ = self.bump();
                self.parse_var_decl(BindingKind::Let, true)
            }
            Tok::KwConst => {
                let _ = self.bump();
                self.parse_var_decl(BindingKind::Const, true)
            }
            Tok::KwIf => self.parse_if(),
            Tok::KwWhile => self.parse_while(),
            Tok::KwFor => self.parse_for(),
            Tok::KwBreak => {
                let _ = self.bump();
                self.eat_semi();
                Ok(Stmt::Break)
            }
            Tok::KwContinue => {
                let _ = self.bump();
                self.eat_semi();
                Ok(Stmt::Continue)
            }
            Tok::KwReturn => {
                let _ = self.bump();
                if matches!(self.peek_kind(), Tok::Semi | Tok::RBrace | Tok::Eof)
                    || self.peek().line_before
                {
                    self.eat_semi();
                    Ok(Stmt::Return(None))
                } else {
                    let expr = self.parse_expr()?;
                    self.eat_semi();
                    Ok(Stmt::Return(Some(expr)))
                }
            }
            Tok::KwThrow => {
                let _ = self.bump();
                let expr = self.parse_expr()?;
                self.eat_semi();
                Ok(Stmt::Throw(expr))
            }
            Tok::KwTry => self.parse_try(),
            Tok::KwAsync if self.peek_at(1) == &Tok::KwFunction => {
                let _ = self.bump();
                self.parse_function_decl(true)
            }
            Tok::KwFunction => self.parse_function_decl(false),
            Tok::KwClass => self.parse_class_decl(),
            Tok::KwImport => self.parse_import(),
            Tok::KwExport => self.parse_export(),
            _ => {
                let expr = self.parse_expr()?;
                self.eat_semi();
                Ok(Stmt::Expr(expr))
            }
        }
    }

    fn parse_block_stmts(&mut self) -> Result<Vec<Stmt>, ParseError> {
        let _ = self.expect(&Tok::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek_kind(), Tok::RBrace | Tok::Eof) {
            stmts.push(self.parse_stmt()?);
        }
        let _ = self.expect(&Tok::RBrace, "'}'")?;
        Ok(stmts)
    }

    fn parse_var_decl(
        &mut self,
        kind: BindingKind,
        consume_semi: bool,
    ) -> Result<Stmt, ParseError> {
        let mut decls = Vec::new();
        loop {
            let pat = self.parse_pattern()?;
            let init = if self.eat(&Tok::Eq) {
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            decls.push((pat, init));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        if consume_semi {
            self.eat_semi();
        }
        Ok(Stmt::VarDecl { kind, decls })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        match self.peek_kind() {
            Tok::LBracket => {
                let _ = self.bump();
                let mut elems = Vec::new();
                let mut rest = None;
                while !matches!(self.peek_kind(), Tok::RBracket | Tok::Eof) {
                    if self.eat(&Tok::Comma) {
                        elems.push(None);
                        continue;
                    }
                    if self.eat(&Tok::DotDotDot) {
                        rest = Some(Box::new(self.parse_pattern()?));
                        let _ = self.eat(&Tok::Comma);
                        break;
                    }
                    let pat = self.parse_pattern()?;
                    let default = if self.eat(&Tok::Eq) {
                        Some(self.parse_assign_expr()?)
                    } else {
                        None
                    };
                    elems.push(Some(PatternWithDefault { pat, default }));
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let _ = self.expect(&Tok::RBracket, "']'")?;
                Ok(Pattern::Array { elems, rest })
            }
            Tok::LBrace => {
                let _ = self.bump();
                let mut props = Vec::new();
                let mut rest = None;
                while !matches!(self.peek_kind(), Tok::RBrace | Tok::Eof) {
                    if self.eat(&Tok::DotDotDot) {
                        rest = Some(self.expect_ident()?);
                        let _ = self.eat(&Tok::Comma);
                        break;
                    }
                    let key = self.expect_prop_name()?;
                    let pat = if self.eat(&Tok::Colon) {
                        self.parse_pattern()?
                    } else {
                        Pattern::Ident(key.clone())
                    };
                    let default = if self.eat(&Tok::Eq) {
                        Some(self.parse_assign_expr()?)
                    } else {
                        None
                    };
                    props.push(ObjPatProp { key, pat, default });
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let _ = self.expect(&Tok::RBrace, "'}'")?;
                Ok(Pattern::Object { props, rest })
            }
            _ => Ok(Pattern::Ident(self.expect_ident()?)),
        }
    }

    fn parse_if(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // if
        let _ = self.expect(&Tok::LParen, "'('")?;
        let cond = self.parse_expr()?;
        let _ = self.expect(&Tok::RParen, "')'")?;
        let then_branch = Box::new(self.parse_stmt()?);
        let else_branch = if self.eat(&Tok::KwElse) {
            Some(Box::new(self.parse_stmt()?))
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then_branch,
            else_branch,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // while
        let _ = self.expect(&Tok::LParen, "'('")?;
        let cond = self.parse_expr()?;
        let _ = self.expect(&Tok::RParen, "')'")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::While { cond, body })
    }

    fn parse_for(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // for
        let _ = self.expect(&Tok::LParen, "'('")?;

        // Check `for (let/const/var pat of iterable)` vs C-style `for (init; cond; update)`
        let saved = self.pos;
        if matches!(self.peek_kind(), Tok::KwVar | Tok::KwLet | Tok::KwConst) {
            let kind = match self.bump().kind {
                Tok::KwVar => BindingKind::Var,
                Tok::KwLet => BindingKind::Let,
                _ => BindingKind::Const,
            };
            if let Ok(pat) = self.parse_pattern()
                && self.eat(&Tok::KwOf)
            {
                let iterable = self.parse_expr()?;
                let _ = self.expect(&Tok::RParen, "')'")?;
                let body = Box::new(self.parse_stmt()?);
                return Ok(Stmt::ForOf {
                    kind: Some(kind),
                    target: pat,
                    iterable,
                    body,
                });
            }
            self.pos = saved;
        } else if let Ok(pat) = self.parse_pattern()
            && self.eat(&Tok::KwOf)
        {
            let iterable = self.parse_expr()?;
            let _ = self.expect(&Tok::RParen, "')'")?;
            let body = Box::new(self.parse_stmt()?);
            return Ok(Stmt::ForOf {
                kind: None,
                target: pat,
                iterable,
                body,
            });
        } else {
            self.pos = saved;
        }

        let init = if self.eat(&Tok::Semi) {
            None
        } else {
            let stmt = match self.peek_kind() {
                Tok::KwVar => {
                    let _ = self.bump();
                    self.parse_var_decl(BindingKind::Var, false)?
                }
                Tok::KwLet => {
                    let _ = self.bump();
                    self.parse_var_decl(BindingKind::Let, false)?
                }
                Tok::KwConst => {
                    let _ = self.bump();
                    self.parse_var_decl(BindingKind::Const, false)?
                }
                _ => Stmt::Expr(self.parse_expr()?),
            };
            let _ = self.expect(&Tok::Semi, "';'")?;
            Some(Box::new(stmt))
        };

        let cond = if self.eat(&Tok::Semi) {
            None
        } else {
            let c = self.parse_expr()?;
            let _ = self.expect(&Tok::Semi, "';'")?;
            Some(c)
        };

        let update = if self.eat(&Tok::RParen) {
            None
        } else {
            let u = self.parse_expr()?;
            let _ = self.expect(&Tok::RParen, "')'")?;
            Some(u)
        };

        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::For {
            init,
            cond,
            update,
            body,
        })
    }

    fn parse_try(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // try
        let body = self.parse_block_stmts()?;
        let (catch_param, catch_body) = if self.eat(&Tok::KwCatch) {
            let param = if self.eat(&Tok::LParen) {
                let p = self.expect_ident()?;
                let _ = self.expect(&Tok::RParen, "')'")?;
                Some(p)
            } else {
                None
            };
            (param, Some(self.parse_block_stmts()?))
        } else {
            (None, None)
        };
        let finally_body = if self.eat(&Tok::KwFinally) {
            Some(self.parse_block_stmts()?)
        } else {
            None
        };
        Ok(Stmt::Try {
            body,
            catch_param,
            catch_body,
            finally_body,
        })
    }

    fn parse_function_decl(&mut self, is_async: bool) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // function
        let name = self.expect_ident()?;
        let params = self.parse_param_list()?;
        let body = self.parse_block_stmts()?;
        Ok(Stmt::FunctionDecl {
            name,
            params,
            body,
            is_async,
        })
    }

    fn parse_import(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // import
        // Side-effect import: `import "mod";`
        if let Tok::Str(specifier) = self.peek_kind().clone() {
            let _ = self.bump();
            self.eat_semi();
            return Ok(Stmt::Import {
                clauses: Vec::new(),
                specifier,
            });
        }

        let mut clauses = Vec::new();
        // Optional default import or namespace or named
        if matches!(self.peek_kind(), Tok::Star | Tok::LBrace) {
            self.parse_import_secondary(&mut clauses)?;
        } else {
            let def_local = self.expect_ident()?;
            clauses.push(ImportClause::Default(def_local));
            if self.eat(&Tok::Comma) {
                self.parse_import_secondary(&mut clauses)?;
            }
        }

        let _ = self.expect(&Tok::KwFrom, "'from'")?;
        let tok = self.bump();
        let specifier = match tok.kind {
            Tok::Str(s) => s,
            other => {
                return Err(ParseError::Unexpected {
                    expected: "module specifier string",
                    found: other,
                    pos: tok.pos,
                });
            }
        };
        self.eat_semi();
        Ok(Stmt::Import { clauses, specifier })
    }

    fn parse_import_secondary(
        &mut self,
        clauses: &mut Vec<ImportClause>,
    ) -> Result<(), ParseError> {
        if self.eat(&Tok::Star) {
            let _ = self.expect(&Tok::KwAs, "'as'")?;
            let ns = self.expect_ident()?;
            clauses.push(ImportClause::Namespace(ns));
        } else if self.eat(&Tok::LBrace) {
            let mut pairs = Vec::new();
            while !matches!(self.peek_kind(), Tok::RBrace | Tok::Eof) {
                let imported = self.expect_prop_name()?;
                let local = if self.eat(&Tok::KwAs) {
                    self.expect_ident()?
                } else {
                    imported.clone()
                };
                pairs.push((imported, local));
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            let _ = self.expect(&Tok::RBrace, "'}'")?;
            clauses.push(ImportClause::Named(pairs));
        }
        Ok(())
    }

    fn parse_export(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // export
        if self.eat(&Tok::KwDefault) {
            let expr = if self.peek_kind() == &Tok::KwAsync && self.peek_at(1) == &Tok::KwFunction {
                let _ = self.bump();
                let _ = self.bump();
                let name = if matches!(self.peek_kind(), Tok::Ident(_)) {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                let params = self.parse_param_list()?;
                let body = self.parse_block_stmts()?;
                Expr::Function {
                    name,
                    params,
                    body,
                    is_arrow: false,
                    is_async: true,
                }
            } else if self.peek_kind() == &Tok::KwFunction {
                let _ = self.bump();
                let name = if matches!(self.peek_kind(), Tok::Ident(_)) {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                let params = self.parse_param_list()?;
                let body = self.parse_block_stmts()?;
                Expr::Function {
                    name,
                    params,
                    body,
                    is_arrow: false,
                    is_async: false,
                }
            } else {
                let e = self.parse_assign_expr()?;
                self.eat_semi();
                e
            };
            return Ok(Stmt::ExportDefault(expr));
        }

        if self.eat(&Tok::LBrace) {
            let mut pairs = Vec::new();
            while !matches!(self.peek_kind(), Tok::RBrace | Tok::Eof) {
                let local = self.expect_ident()?;
                let exported = if self.eat(&Tok::KwAs) {
                    self.expect_prop_name()?
                } else {
                    local.clone()
                };
                pairs.push((local, exported));
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            let _ = self.expect(&Tok::RBrace, "'}'")?;
            self.eat_semi();
            return Ok(Stmt::ExportNamed(pairs));
        }

        let decl = self.parse_stmt()?;
        Ok(Stmt::ExportDecl(Box::new(decl)))
    }

    fn parse_class_decl(&mut self) -> Result<Stmt, ParseError> {
        let _ = self.bump(); // class
        let name = self.expect_ident()?;
        let super_class = if self.eat(&Tok::KwExtends) {
            Some(self.parse_left_hand_expr()?)
        } else {
            None
        };
        let _ = self.expect(&Tok::LBrace, "'{'")?;
        let mut constructor = None;
        let mut methods = Vec::new();
        while !matches!(self.peek_kind(), Tok::RBrace | Tok::Eof) {
            if self.eat(&Tok::Semi) {
                continue;
            }
            let is_static = self.eat(&Tok::KwStatic);
            let is_async = self.peek_kind() == &Tok::KwAsync && self.peek_at(1) != &Tok::LParen;
            if is_async {
                let _ = self.bump();
            }
            let method_name = self.expect_prop_name()?;
            let params = self.parse_param_list()?;
            let body = self.parse_block_stmts()?;
            if !is_static && !is_async && method_name == "constructor" {
                constructor = Some((params, body));
            } else {
                methods.push(ClassMethod {
                    name: method_name,
                    is_static,
                    is_async,
                    params,
                    body,
                });
            }
        }
        let _ = self.expect(&Tok::RBrace, "'}'")?;
        Ok(Stmt::ClassDecl {
            name,
            super_class,
            constructor,
            methods,
        })
    }

    fn parse_param_list(&mut self) -> Result<Vec<Param>, ParseError> {
        let _ = self.expect(&Tok::LParen, "'('")?;
        let mut params = Vec::new();
        while !matches!(self.peek_kind(), Tok::RParen | Tok::Eof) {
            let is_rest = self.eat(&Tok::DotDotDot);
            let pat = self.parse_pattern()?;
            let default = if !is_rest && self.eat(&Tok::Eq) {
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            params.push(Param {
                pat,
                default,
                is_rest,
            });
            if is_rest || !self.eat(&Tok::Comma) {
                break;
            }
        }
        let _ = self.expect(&Tok::RParen, "')'")?;
        Ok(params)
    }

    fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.parse_assign_expr()
    }

    fn parse_assign_expr(&mut self) -> Result<Expr, ParseError> {
        // Lookahead for arrow function: `ident => ...` or `(params) => ...`
        if let Some(arrow) = self.try_parse_arrow_fn()? {
            return Ok(arrow);
        }

        let left = self.parse_cond_expr()?;
        let op = match self.peek_kind() {
            Tok::Eq => Some(AssignOp::Assign),
            Tok::PlusEq => Some(AssignOp::AddAssign),
            Tok::MinusEq => Some(AssignOp::SubAssign),
            Tok::StarEq => Some(AssignOp::MulAssign),
            Tok::SlashEq => Some(AssignOp::DivAssign),
            Tok::PercentEq => Some(AssignOp::ModAssign),
            _ => None,
        };
        if let Some(assign_op) = op {
            let pos = self.bump().pos;
            if !matches!(
                left,
                Expr::Ident(_) | Expr::Member { .. } | Expr::Index { .. }
            ) {
                return Err(ParseError::InvalidAssignTarget(pos));
            }
            let right = self.parse_assign_expr()?;
            return Ok(Expr::Assign {
                op: assign_op,
                target: Box::new(left),
                value: Box::new(right),
            });
        }
        Ok(left)
    }

    fn try_parse_arrow_fn(&mut self) -> Result<Option<Expr>, ParseError> {
        let saved = self.pos;
        let is_async = self.peek_kind() == &Tok::KwAsync
            && (self.peek_at(1) == &Tok::LParen
                || (matches!(
                    self.peek_at(1),
                    Tok::Ident(_) | Tok::KwFrom | Tok::KwAs | Tok::KwAsync
                ) && self.peek_at(2) == &Tok::Arrow));
        if is_async {
            let _ = self.bump();
        }

        if let Some(name) = match self.peek_kind() {
            Tok::Ident(s) => Some(s.clone()),
            Tok::KwAsync => Some(String::from("async")),
            Tok::KwFrom => Some(String::from("from")),
            Tok::KwAs => Some(String::from("as")),
            _ => None,
        } && self.peek_at(1) == &Tok::Arrow
        {
            let _ = self.bump();
            let _ = self.bump();
            let body = self.parse_arrow_body()?;
            return Ok(Some(Expr::Function {
                name: None,
                params: vec![Param {
                    pat: Pattern::Ident(name),
                    default: None,
                    is_rest: false,
                }],
                body,
                is_arrow: true,
                is_async,
            }));
        }

        if self.peek_kind() == &Tok::LParen {
            if let Ok(params) = self.parse_param_list()
                && self.eat(&Tok::Arrow)
            {
                let body = self.parse_arrow_body()?;
                return Ok(Some(Expr::Function {
                    name: None,
                    params,
                    body,
                    is_arrow: true,
                    is_async,
                }));
            }
            self.pos = saved;
        } else if is_async {
            self.pos = saved;
        }
        Ok(None)
    }

    fn parse_arrow_body(&mut self) -> Result<Vec<Stmt>, ParseError> {
        if self.peek_kind() == &Tok::LBrace {
            self.parse_block_stmts()
        } else {
            let expr = self.parse_assign_expr()?;
            Ok(vec![Stmt::Return(Some(expr))])
        }
    }

    fn parse_cond_expr(&mut self) -> Result<Expr, ParseError> {
        let test = self.parse_binary_expr(1)?;
        if self.eat(&Tok::Question) {
            let consequent = self.parse_assign_expr()?;
            let _ = self.expect(&Tok::Colon, "':'")?;
            let alternate = self.parse_assign_expr()?;
            return Ok(Expr::Cond {
                test: Box::new(test),
                consequent: Box::new(consequent),
                alternate: Box::new(alternate),
            });
        }
        Ok(test)
    }

    fn parse_binary_expr(&mut self, min_prec: u8) -> Result<Expr, ParseError> {
        let mut left = self.parse_unary_expr()?;
        while let Some((prec, right_assoc)) = infix_precedence(self.peek_kind()) {
            if prec < min_prec {
                break;
            }
            let op_tok = self.bump().kind;
            let next_min = if right_assoc { prec } else { prec + 1 };
            let right = self.parse_binary_expr(next_min)?;

            left = match op_tok {
                Tok::AmpAmp => Expr::Logical {
                    op: LogicalOp::And,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                Tok::PipePipe => Expr::Logical {
                    op: LogicalOp::Or,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                Tok::QuestionQuestion => Expr::Logical {
                    op: LogicalOp::Nullish,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                other => Expr::Binary {
                    op: tok_to_binop(&other),
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn parse_unary_expr(&mut self) -> Result<Expr, ParseError> {
        match self.peek_kind() {
            Tok::Minus => {
                let _ = self.bump();
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    arg: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::Plus => {
                let _ = self.bump();
                Ok(Expr::Unary {
                    op: UnaryOp::Pos,
                    arg: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::Bang => {
                let _ = self.bump();
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    arg: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::Tilde => {
                let _ = self.bump();
                Ok(Expr::Unary {
                    op: UnaryOp::BitNot,
                    arg: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::KwTypeof => {
                let _ = self.bump();
                Ok(Expr::Unary {
                    op: UnaryOp::Typeof,
                    arg: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::KwVoid => {
                let _ = self.bump();
                Ok(Expr::Unary {
                    op: UnaryOp::Void,
                    arg: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::KwDelete => {
                let _ = self.bump();
                Ok(Expr::Delete(Box::new(self.parse_unary_expr()?)))
            }
            Tok::KwAwait => {
                let _ = self.bump();
                Ok(Expr::Await(Box::new(self.parse_unary_expr()?)))
            }
            Tok::PlusPlus => {
                let _ = self.bump();
                Ok(Expr::Update {
                    op_inc: true,
                    prefix: true,
                    target: Box::new(self.parse_unary_expr()?),
                })
            }
            Tok::MinusMinus => {
                let _ = self.bump();
                Ok(Expr::Update {
                    op_inc: false,
                    prefix: true,
                    target: Box::new(self.parse_unary_expr()?),
                })
            }
            _ => {
                let expr = self.parse_left_hand_expr()?;
                if !self.peek().line_before {
                    if self.eat(&Tok::PlusPlus) {
                        return Ok(Expr::Update {
                            op_inc: true,
                            prefix: false,
                            target: Box::new(expr),
                        });
                    }
                    if self.eat(&Tok::MinusMinus) {
                        return Ok(Expr::Update {
                            op_inc: false,
                            prefix: false,
                            target: Box::new(expr),
                        });
                    }
                }
                Ok(expr)
            }
        }
    }

    fn parse_left_hand_expr(&mut self) -> Result<Expr, ParseError> {
        let mut expr = if self.eat(&Tok::KwNew) {
            let callee = self.parse_member_only_expr()?;
            let args = if self.peek_kind() == &Tok::LParen {
                self.parse_call_args()?
            } else {
                Vec::new()
            };
            Expr::New {
                callee: Box::new(callee),
                args,
            }
        } else {
            self.parse_primary_expr()?
        };

        loop {
            match self.peek_kind() {
                Tok::Dot => {
                    let _ = self.bump();
                    let prop = self.expect_prop_name()?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        prop,
                        optional: false,
                    };
                }
                Tok::LBracket => {
                    let _ = self.bump();
                    let index = self.parse_expr()?;
                    let _ = self.expect(&Tok::RBracket, "']'")?;
                    expr = Expr::Index {
                        object: Box::new(expr),
                        index: Box::new(index),
                        optional: false,
                    };
                }
                Tok::LParen => {
                    let args = self.parse_call_args()?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: false,
                    };
                }
                Tok::QuestionDot => {
                    let _ = self.bump();
                    if self.peek_kind() == &Tok::LBracket {
                        let _ = self.bump();
                        let index = self.parse_expr()?;
                        let _ = self.expect(&Tok::RBracket, "']'")?;
                        expr = Expr::Index {
                            object: Box::new(expr),
                            index: Box::new(index),
                            optional: true,
                        };
                    } else if self.peek_kind() == &Tok::LParen {
                        let args = self.parse_call_args()?;
                        expr = Expr::Call {
                            callee: Box::new(expr),
                            args,
                            optional: true,
                        };
                    } else {
                        let prop = self.expect_prop_name()?;
                        expr = Expr::Member {
                            object: Box::new(expr),
                            prop,
                            optional: true,
                        };
                    }
                }
                _ => break,
            }
        }

        Ok(expr)
    }

    fn parse_member_only_expr(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary_expr()?;
        loop {
            match self.peek_kind() {
                Tok::Dot => {
                    let _ = self.bump();
                    let prop = self.expect_prop_name()?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        prop,
                        optional: false,
                    };
                }
                Tok::LBracket => {
                    let _ = self.bump();
                    let index = self.parse_expr()?;
                    let _ = self.expect(&Tok::RBracket, "']'")?;
                    expr = Expr::Index {
                        object: Box::new(expr),
                        index: Box::new(index),
                        optional: false,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, ParseError> {
        let _ = self.expect(&Tok::LParen, "'('")?;
        let mut args = Vec::new();
        while !matches!(self.peek_kind(), Tok::RParen | Tok::Eof) {
            if self.eat(&Tok::DotDotDot) {
                args.push(CallArg::Spread(self.parse_assign_expr()?));
            } else {
                args.push(CallArg::Expr(self.parse_assign_expr()?));
            }
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let _ = self.expect(&Tok::RParen, "')'")?;
        Ok(args)
    }

    fn parse_primary_expr(&mut self) -> Result<Expr, ParseError> {
        let tok = self.bump();
        match tok.kind {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Str(s) | Tok::TemplateNoSub(s) => Ok(Expr::Str(s)),
            Tok::Regex(p, f) => Ok(Expr::Regex(p, f)),
            Tok::TemplateHead(head) => {
                let mut quasis = vec![head];
                let mut exprs = Vec::new();
                loop {
                    exprs.push(self.parse_expr()?);
                    let next = self.bump();
                    match next.kind {
                        Tok::TemplateMid(mid) => quasis.push(mid),
                        Tok::TemplateTail(tail) => {
                            quasis.push(tail);
                            break;
                        }
                        other => {
                            return Err(ParseError::Unexpected {
                                expected: "template continuation",
                                found: other,
                                pos: next.pos,
                            });
                        }
                    }
                }
                Ok(Expr::Template { quasis, exprs })
            }
            Tok::KwTrue => Ok(Expr::Bool(true)),
            Tok::KwFalse => Ok(Expr::Bool(false)),
            Tok::KwNull => Ok(Expr::Null),
            Tok::KwUndefined => Ok(Expr::Undefined),
            Tok::KwThis => Ok(Expr::This),
            Tok::KwSuper => Ok(Expr::Super),
            Tok::Ident(name) => Ok(Expr::Ident(name)),
            Tok::KwFrom => Ok(Expr::Ident(String::from("from"))),
            Tok::KwAs => Ok(Expr::Ident(String::from("as"))),
            Tok::KwAsync => {
                if self.eat(&Tok::KwFunction) {
                    let name = if let Tok::Ident(s) = self.peek_kind().clone() {
                        let _ = self.bump();
                        Some(s)
                    } else {
                        None
                    };
                    let params = self.parse_param_list()?;
                    let body = self.parse_block_stmts()?;
                    Ok(Expr::Function {
                        name,
                        params,
                        body,
                        is_arrow: false,
                        is_async: true,
                    })
                } else {
                    Ok(Expr::Ident(String::from("async")))
                }
            }
            Tok::LParen => {
                let inner = self.parse_expr()?;
                let _ = self.expect(&Tok::RParen, "')'")?;
                Ok(inner)
            }
            Tok::LBracket => {
                let mut elems = Vec::new();
                while !matches!(self.peek_kind(), Tok::RBracket | Tok::Eof) {
                    if self.eat(&Tok::DotDotDot) {
                        elems.push(ArrayElem::Spread(self.parse_assign_expr()?));
                    } else {
                        elems.push(ArrayElem::Expr(self.parse_assign_expr()?));
                    }
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let _ = self.expect(&Tok::RBracket, "']'")?;
                Ok(Expr::Array(elems))
            }
            Tok::LBrace => {
                let mut entries = Vec::new();
                while !matches!(self.peek_kind(), Tok::RBrace | Tok::Eof) {
                    if self.eat(&Tok::DotDotDot) {
                        entries.push(ObjEntry::Spread(self.parse_assign_expr()?));
                    } else if self.eat(&Tok::LBracket) {
                        let key_expr = self.parse_expr()?;
                        let _ = self.expect(&Tok::RBracket, "']'")?;
                        let value = if self.peek_kind() == &Tok::LParen {
                            let params = self.parse_param_list()?;
                            let body = self.parse_block_stmts()?;
                            Expr::Function {
                                name: None,
                                params,
                                body,
                                is_arrow: false,
                                is_async: false,
                            }
                        } else {
                            let _ = self.expect(&Tok::Colon, "':'")?;
                            self.parse_assign_expr()?
                        };
                        entries.push(ObjEntry::Prop {
                            key: ObjKey::Computed(key_expr),
                            value,
                        });
                    } else {
                        let method_async = self.peek_kind() == &Tok::KwAsync
                            && !matches!(
                                self.peek_at(1),
                                Tok::Colon | Tok::Comma | Tok::RBrace | Tok::LParen
                            );
                        if method_async {
                            let _ = self.bump();
                        }
                        let name = self.expect_prop_name()?;
                        let value = if self.eat(&Tok::Colon) {
                            self.parse_assign_expr()?
                        } else if self.peek_kind() == &Tok::LParen {
                            let params = self.parse_param_list()?;
                            let body = self.parse_block_stmts()?;
                            Expr::Function {
                                name: Some(name.clone()),
                                params,
                                body,
                                is_arrow: false,
                                is_async: method_async,
                            }
                        } else {
                            Expr::Ident(name.clone())
                        };
                        entries.push(ObjEntry::Prop {
                            key: ObjKey::Ident(name),
                            value,
                        });
                    }
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let _ = self.expect(&Tok::RBrace, "'}'")?;
                Ok(Expr::Object(entries))
            }
            Tok::KwFunction => {
                let name = if let Tok::Ident(s) = self.peek_kind().clone() {
                    let _ = self.bump();
                    Some(s)
                } else {
                    None
                };
                let params = self.parse_param_list()?;
                let body = self.parse_block_stmts()?;
                Ok(Expr::Function {
                    name,
                    params,
                    body,
                    is_arrow: false,
                    is_async: false,
                })
            }
            other => Err(ParseError::Unexpected {
                expected: "expression",
                found: other,
                pos: tok.pos,
            }),
        }
    }
}

fn infix_precedence(tok: &Tok) -> Option<(u8, bool)> {
    match tok {
        Tok::QuestionQuestion => Some((1, false)),
        Tok::PipePipe => Some((2, false)),
        Tok::AmpAmp => Some((3, false)),
        Tok::Pipe => Some((4, false)),
        Tok::Caret => Some((5, false)),
        Tok::Amp => Some((6, false)),
        Tok::EqEq | Tok::BangEq | Tok::EqEqEq | Tok::BangEqEq => Some((7, false)),
        Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge | Tok::KwIn | Tok::KwInstanceof => Some((8, false)),
        Tok::Shl | Tok::Shr | Tok::Ushr => Some((9, false)),
        Tok::Plus | Tok::Minus => Some((10, false)),
        Tok::Star | Tok::Slash | Tok::Percent => Some((11, false)),
        Tok::StarStar => Some((12, true)),
        _ => None,
    }
}

fn tok_to_binop(tok: &Tok) -> BinOp {
    match tok {
        Tok::Plus => BinOp::Add,
        Tok::Minus => BinOp::Sub,
        Tok::Star => BinOp::Mul,
        Tok::Slash => BinOp::Div,
        Tok::Percent => BinOp::Mod,
        Tok::StarStar => BinOp::Pow,
        Tok::EqEq => BinOp::Eq,
        Tok::BangEq => BinOp::Ne,
        Tok::EqEqEq => BinOp::StrictEq,
        Tok::BangEqEq => BinOp::StrictNe,
        Tok::Lt => BinOp::Lt,
        Tok::Le => BinOp::Le,
        Tok::Gt => BinOp::Gt,
        Tok::Ge => BinOp::Ge,
        Tok::Amp => BinOp::BitAnd,
        Tok::Pipe => BinOp::BitOr,
        Tok::Caret => BinOp::BitXor,
        Tok::Shl => BinOp::Shl,
        Tok::Shr => BinOp::Shr,
        Tok::Ushr => BinOp::Ushr,
        Tok::KwInstanceof => BinOp::Instanceof,
        _ => BinOp::In,
    }
}
