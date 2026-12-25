//! Recursive-descent parser: tokens -> `Program`.
//!
//! ```text
//! program  := (stmt NEWLINE)*
//! stmt     := effect | IDENT '=' expr | expr
//! effect   := 'effect' IDENT '(' (param (',' param)* ','?)? ')' '{' (stmt NEWLINE?)* '}'
//! param    := IDENT ('=' expr)?
//! expr     := or ('|' IDENT args?)*
//! or       := and ('or' and)*                  # this and the next three only inside effects
//! and      := not ('and' not)*
//! not      := 'not' not | cmp
//! cmp      := sum (('<'|'<='|'>'|'>='|'=='|'!=') sum)?
//! sum      := term (('+'|'-') term)*
//! term     := unary (('*'|'/') unary)*
//! unary    := '-' unary | atom
//! atom     := NUM | CLOCK | STRING | 'true' | 'false' | IDENT args? | list | '(' expr (',' expr)* ','? ')'
//! list     := '[' (expr (',' expr)* ','?)? ']'
//! args     := '(' (arg (',' arg)* ','?)? ')'
//! arg      := (IDENT '=')? expr
//! ```
//!
//! `effect`, `and`, `or` and `not` are words only where they can be nothing else, so scripts
//! that use them as names keep working.

use crate::ast::{
    Arg, BinOp, Call, EffectDecl, Expr, ExprKind, ParamDecl, Program, Span, Stmt, StmtKind,
};
use crate::error::LangError;
use crate::lexer::{Tok, Token, tokenize_prefix};

/// How deep expressions (inside effects: also chains of operators) and template blocks nest.
pub const MAX_DEPTH: usize = 64;
pub const MAX_STATEMENTS: usize = 10_000;

/// The form of an effect, for errors.
const EFFECT_FORM: &str = "effect name(a, b=1) { picture | opacity(b) }";

pub fn parse(src: &str) -> Result<Program, LangError> {
    run(src, false, Parser::program)
}

/// Parses with `f`. With a lexical error the parser still reads the tokens before it, and the
/// parse error wins when it comes earlier (when the parser stopped before reaching the error).
fn run<'a, T>(
    src: &'a str,
    fx: bool,
    f: impl FnOnce(&mut Parser<'a>) -> Result<T, LangError>,
) -> Result<T, LangError> {
    let (toks, lexical) = tokenize_prefix(src);
    let mut p = Parser {
        src,
        toks,
        pos: 0,
        depth: 0,
        fx,
    };
    let out = f(&mut p);
    match lexical {
        None => out,
        Some(e) => match out {
            Err(first) if p.pos + 1 < p.toks.len() => Err(first),
            _ => Err(e),
        },
    }
}

/// One effect definition, alone in `src` (comments and blank lines aside).
pub fn parse_effect(src: &str) -> Result<EffectDecl, LangError> {
    run(src, false, Parser::whole_effect)
}

/// One expression with the operators of effects, alone in `src`; newlines count as spaces.
pub fn parse_fx_expr(src: &str) -> Result<Expr, LangError> {
    run(src, true, Parser::whole_expr)
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    depth: usize,
    /// Inside an effect: comparisons, `and`, `or`, `not`; chains of operators count as depth.
    fx: bool,
}

impl Parser<'_> {
    fn whole_effect(&mut self) -> Result<EffectDecl, LangError> {
        self.skip_newlines();
        if !self.at_word("effect") || !matches!(self.peek_at(1), Tok::Ident(_)) {
            return Err(LangError::new(
                self.span(),
                format!(
                    "expected an effect definition, found {}; the form is {EFFECT_FORM}",
                    self.peek().describe()
                ),
            ));
        }
        let def = self.effect()?;
        self.skip_newlines();
        if *self.peek() != Tok::Eof {
            return Err(LangError::new(
                self.span(),
                format!(
                    "unexpected {} after the definition: one effect per text",
                    self.peek().describe()
                ),
            ));
        }
        Ok(def)
    }

    fn whole_expr(&mut self) -> Result<Expr, LangError> {
        self.toks.retain(|t| t.tok != Tok::Newline);
        if *self.peek() == Tok::Eof {
            return Err(LangError::new(
                self.span(),
                "expected a value, found nothing",
            ));
        }
        let e = self.expr()?;
        if *self.peek() != Tok::Eof {
            return Err(LangError::new(
                self.span(),
                format!("unexpected {} after the value", self.peek().describe()),
            ));
        }
        Ok(e)
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, k: usize) -> &Tok {
        &self.toks[(self.pos + k).min(self.toks.len() - 1)].tok
    }

    fn span(&self) -> Span {
        self.toks[self.pos].span
    }

    fn at_word(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Ident(w) if w == word)
    }

    fn bump(&mut self) -> (Tok, Span) {
        let t = &self.toks[self.pos];
        let out = (t.tok.clone(), t.span);
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        out
    }

    fn skip_newlines(&mut self) {
        while *self.peek() == Tok::Newline {
            self.bump();
        }
    }

    fn expect(&mut self, want: &Tok, ctx: &str) -> Result<Span, LangError> {
        if self.peek() == want {
            Ok(self.bump().1)
        } else {
            Err(LangError::new(
                self.span(),
                format!(
                    "expected {} {ctx}, found {}",
                    want.describe(),
                    self.peek().describe()
                ),
            ))
        }
    }

    /// The source text of tokens `from..to`.
    fn text(&self, from: usize, to: usize) -> String {
        let (a, b) = (
            &self.toks[from].bytes,
            &self.toks[to.saturating_sub(1)].bytes,
        );
        self.src.get(a.start..b.end).unwrap_or("").to_string()
    }

    fn program(&mut self) -> Result<Program, LangError> {
        let mut stmts = Vec::new();
        loop {
            self.skip_newlines();
            if *self.peek() == Tok::Eof {
                break;
            }
            if stmts.len() >= MAX_STATEMENTS {
                return Err(LangError::new(
                    self.span(),
                    format!("more than {MAX_STATEMENTS} statements"),
                ));
            }
            stmts.push(self.stmt()?);
            match self.peek() {
                Tok::Newline | Tok::Eof => {}
                other => return Err(self.after_statement(other)),
            }
        }
        Ok(Program { stmts })
    }

    fn after_statement(&self, other: &Tok) -> LangError {
        let hint = if matches!(other, Tok::Ident(_) | Tok::Num { .. } | Tok::Str(_)) {
            " (statements are one per line; did you forget a ',' or '|'?)"
        } else {
            ""
        };
        LangError::new(
            self.span(),
            format!("unexpected {} after statement{hint}", other.describe()),
        )
    }

    fn stmt(&mut self) -> Result<Stmt, LangError> {
        let span = self.span();
        if self.at_word("effect") && matches!(self.peek_at(1), Tok::Ident(_)) {
            if self.fx {
                return Err(LangError::new(
                    span,
                    "an effect cannot be defined inside another effect",
                ));
            }
            return Ok(Stmt {
                kind: StmtKind::Effect(Box::new(self.effect()?)),
                span,
            });
        }
        if let (Tok::Ident(name), Tok::Eq) = (self.peek().clone(), self.peek_at(1).clone()) {
            self.bump();
            self.bump();
            if matches!(self.peek(), Tok::Newline | Tok::Eof)
                || (self.fx && *self.peek() == Tok::RBrace)
            {
                return Err(LangError::new(
                    self.span(),
                    format!("missing value after '{name} ='"),
                ));
            }
            let expr = self.expr()?;
            return Ok(Stmt {
                kind: StmtKind::Assign { name, expr },
                span,
            });
        }
        let expr = self.expr()?;
        Ok(Stmt {
            kind: StmtKind::Expr(expr),
            span,
        })
    }

    /// `effect name(params) { … }`, at the word `effect`.
    fn effect(&mut self) -> Result<EffectDecl, LangError> {
        let first = self.pos;
        let outer = self.fx;
        self.fx = true;
        self.bump();
        let name_span = self.span();
        let Tok::Ident(name) = self.bump().0 else {
            return Err(LangError::new(name_span, "expected the name of the effect"));
        };
        if *self.peek() != Tok::LParen {
            return Err(LangError::new(
                self.span(),
                format!(
                    "expected '(' after effect {name}, found {}; the form is {EFFECT_FORM}",
                    self.peek().describe()
                ),
            ));
        }
        self.bump();
        let mut params: Vec<ParamDecl> = Vec::new();
        while *self.peek() != Tok::RParen {
            let span = self.span();
            let Tok::Ident(pname) = self.peek().clone() else {
                return Err(LangError::new(
                    span,
                    format!(
                        "expected a parameter name, found {}; parameters are name or name=default",
                        self.peek().describe()
                    ),
                ));
            };
            self.bump();
            let default = if *self.peek() == Tok::Eq {
                self.bump();
                let from = self.pos;
                let e = self.expr()?;
                Some((e, self.text(from, self.pos)))
            } else {
                None
            };
            params.push(ParamDecl {
                name: pname,
                span,
                default,
            });
            if *self.peek() == Tok::Comma {
                self.bump();
            } else {
                break;
            }
        }
        self.expect(&Tok::RParen, "to close the parameters")?;
        // The brace may stand on the next line.
        let after = self.pos;
        self.skip_newlines();
        if *self.peek() != Tok::LBrace {
            self.pos = after;
            return Err(LangError::new(
                self.span(),
                format!(
                    "expected '{{' to start the body of effect {name}, found {}; the form is {EFFECT_FORM}",
                    self.peek().describe()
                ),
            ));
        }
        let open = self.bump().1;
        let mut body = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek() {
                Tok::RBrace => break,
                Tok::Eof => {
                    return Err(LangError::new(
                        open,
                        format!("the '{{' of effect {name} is never closed with '}}'"),
                    ));
                }
                _ => {}
            }
            if body.len() >= MAX_STATEMENTS {
                return Err(LangError::new(
                    self.span(),
                    format!("more than {MAX_STATEMENTS} lines in an effect"),
                ));
            }
            body.push(self.stmt()?);
            match self.peek() {
                Tok::Newline | Tok::RBrace => {}
                Tok::Eof => {
                    return Err(LangError::new(
                        open,
                        format!("the '{{' of effect {name} is never closed with '}}'"),
                    ));
                }
                other => return Err(self.after_statement(other)),
            }
        }
        self.bump();
        self.fx = outer;
        Ok(EffectDecl {
            name,
            name_span,
            params,
            body,
            source: self.text(first, self.pos),
        })
    }

    fn enter(&mut self) -> Result<(), LangError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(LangError::new(
                self.span(),
                format!("expression nested deeper than {MAX_DEPTH}"),
            ));
        }
        Ok(())
    }

    /// One more operator in a chain: inside effects a chain counts as nesting, so that the
    /// tree an evaluator walks stays shallow.
    fn chain(&mut self, n: &mut usize) -> Result<(), LangError> {
        if self.fx {
            *n += 1;
            self.enter()?;
        }
        Ok(())
    }

    fn only_in_effects(&self, what: &str) -> LangError {
        LangError::new(
            self.span(),
            format!(
                "{what} works only inside effect definitions and drawings; scripts have no comparisons or conditions"
            ),
        )
    }

    fn expr(&mut self) -> Result<Expr, LangError> {
        self.enter()?;
        let mut base = self.or()?;
        let mut n = 0;
        while *self.peek() == Tok::Pipe {
            self.bump();
            // Inside effects a chain of operations counts as nesting, like other chains.
            self.chain(&mut n)?;
            let span = self.span();
            let name = match self.bump().0 {
                Tok::Ident(n) => n,
                other => {
                    return Err(LangError::new(
                        span,
                        format!(
                            "expected an operation name after '|', found {}",
                            other.describe()
                        ),
                    ));
                }
            };
            let args = if *self.peek() == Tok::LParen {
                self.args()?
            } else {
                Vec::new()
            };
            let bspan = base.span;
            base = Expr {
                kind: ExprKind::Pipe {
                    base: Box::new(base),
                    op: Call { name, args, span },
                },
                span: bspan,
            };
        }
        self.depth -= 1 + n;
        Ok(base)
    }

    fn binary(op: BinOp, lhs: Expr, rhs: Expr, span: Span) -> Expr {
        Expr {
            kind: ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            span,
        }
    }

    fn or(&mut self) -> Result<Expr, LangError> {
        let mut lhs = self.and()?;
        let mut n = 0;
        while self.at_word("or") {
            if !self.fx {
                return Err(self.only_in_effects("'or'"));
            }
            let span = self.bump().1;
            self.chain(&mut n)?;
            let rhs = self.and()?;
            lhs = Self::binary(BinOp::Or, lhs, rhs, span);
        }
        self.depth -= n;
        Ok(lhs)
    }

    fn and(&mut self) -> Result<Expr, LangError> {
        let mut lhs = self.not()?;
        let mut n = 0;
        while self.at_word("and") {
            if !self.fx {
                return Err(self.only_in_effects("'and'"));
            }
            let span = self.bump().1;
            self.chain(&mut n)?;
            let rhs = self.not()?;
            lhs = Self::binary(BinOp::And, lhs, rhs, span);
        }
        self.depth -= n;
        Ok(lhs)
    }

    /// Whether `t` can start a value.
    fn starts_value(t: &Tok) -> bool {
        matches!(
            t,
            Tok::Num { .. }
                | Tok::Clock(_)
                | Tok::Str(_)
                | Tok::Ident(_)
                | Tok::LParen
                | Tok::LBracket
                | Tok::Minus
                | Tok::Plus
        )
    }

    fn not(&mut self) -> Result<Expr, LangError> {
        // In scripts `not(…)` stays a call and a lone `not` a name, as they always were.
        let next = self.peek_at(1);
        if self.at_word("not") && Self::starts_value(next) && (self.fx || *next != Tok::LParen) {
            if !self.fx {
                return Err(self.only_in_effects("'not'"));
            }
            let span = self.bump().1;
            self.enter()?;
            let inner = self.not()?;
            self.depth -= 1;
            return Ok(Expr {
                kind: ExprKind::Not(Box::new(inner)),
                span,
            });
        }
        self.cmp()
    }

    fn cmp_op(t: &Tok) -> Option<BinOp> {
        Some(match t {
            Tok::Lt => BinOp::Lt,
            Tok::Le => BinOp::Le,
            Tok::Gt => BinOp::Gt,
            Tok::Ge => BinOp::Ge,
            Tok::EqEq => BinOp::Eq,
            Tok::Ne => BinOp::Ne,
            _ => return None,
        })
    }

    fn cmp(&mut self) -> Result<Expr, LangError> {
        let lhs = self.sum()?;
        let Some(op) = Self::cmp_op(self.peek()) else {
            return Ok(lhs);
        };
        if !self.fx {
            return Err(self.only_in_effects(&format!("'{}'", op.symbol())));
        }
        let span = self.bump().1;
        self.enter()?;
        let rhs = self.sum()?;
        self.depth -= 1;
        if let Some(next) = Self::cmp_op(self.peek()) {
            return Err(LangError::new(
                self.span(),
                format!(
                    "comparisons do not chain: write a {} b and b {} c",
                    op.symbol(),
                    next.symbol()
                ),
            ));
        }
        Ok(Self::binary(op, lhs, rhs, span))
    }

    fn sum(&mut self) -> Result<Expr, LangError> {
        let mut lhs = self.term()?;
        let mut n = 0;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            let span = self.bump().1;
            self.chain(&mut n)?;
            let rhs = self.term()?;
            lhs = Self::binary(op, lhs, rhs, span);
        }
        self.depth -= n;
        Ok(lhs)
    }

    fn term(&mut self) -> Result<Expr, LangError> {
        let mut lhs = self.unary()?;
        let mut n = 0;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => break,
            };
            let span = self.bump().1;
            self.chain(&mut n)?;
            let rhs = self.unary()?;
            lhs = Self::binary(op, lhs, rhs, span);
        }
        self.depth -= n;
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr, LangError> {
        // A leading `+` only marks a signed amount (`trim_in(+0.5s)`).
        if *self.peek() == Tok::Plus {
            self.bump();
            self.enter()?;
            let inner = self.unary();
            self.depth -= 1;
            return inner;
        }
        if *self.peek() == Tok::Minus {
            let span = self.bump().1;
            self.enter()?;
            let inner = self.unary()?;
            self.depth -= 1;
            return Ok(Expr {
                kind: ExprKind::Neg(Box::new(inner)),
                span,
            });
        }
        self.atom()
    }

    fn atom(&mut self) -> Result<Expr, LangError> {
        let at = self.pos;
        let (tok, span) = self.bump();
        let kind = match tok {
            Tok::Num { text, unit } => ExprKind::Num { text, unit },
            Tok::Clock(c) => ExprKind::Clock(c),
            Tok::Str(s) => ExprKind::Str(s),
            Tok::Ident(name) => match name.as_str() {
                "true" => ExprKind::Bool(true),
                "false" => ExprKind::Bool(false),
                "and" | "or" | "not" if self.fx => {
                    self.pos = at; // the error is about this token (see `run`)
                    return Err(LangError::new(
                        span,
                        format!("expected a value, found the word '{name}'"),
                    ));
                }
                _ if *self.peek() == Tok::LParen => {
                    let args = self.args()?;
                    ExprKind::Call(Call { name, args, span })
                }
                _ => ExprKind::Ident(name),
            },
            Tok::LBracket => {
                let mut items = Vec::new();
                while *self.peek() != Tok::RBracket {
                    items.push(self.expr()?);
                    if *self.peek() == Tok::Comma {
                        self.bump();
                    } else {
                        break;
                    }
                }
                self.expect(&Tok::RBracket, "to close the list")?;
                ExprKind::List(items)
            }
            Tok::LParen => {
                let first = self.expr()?;
                if *self.peek() == Tok::Comma {
                    let mut items = vec![first];
                    while *self.peek() == Tok::Comma {
                        self.bump();
                        if *self.peek() == Tok::RParen {
                            break;
                        }
                        items.push(self.expr()?);
                    }
                    self.expect(&Tok::RParen, "to close the tuple")?;
                    ExprKind::List(items)
                } else {
                    self.expect(&Tok::RParen, "to close the parenthesis")?;
                    return Ok(first);
                }
            }
            other => {
                self.pos = at; // the error is about this token (see `run`)
                return Err(LangError::new(
                    span,
                    format!("expected a value, found {}", other.describe()),
                ));
            }
        };
        Ok(Expr { kind, span })
    }

    fn args(&mut self) -> Result<Vec<Arg>, LangError> {
        self.expect(&Tok::LParen, "to start arguments")?;
        let mut args: Vec<Arg> = Vec::new();
        while *self.peek() != Tok::RParen {
            let span = self.span();
            let name = match (self.peek().clone(), self.peek_at(1).clone()) {
                (Tok::Ident(n), Tok::Eq) => {
                    self.bump();
                    self.bump();
                    Some(n)
                }
                _ => None,
            };
            if name.is_none() && args.iter().any(|a| a.name.is_some()) {
                return Err(LangError::new(
                    span,
                    "positional argument after a keyword argument",
                ));
            }
            let value = self.expr()?;
            args.push(Arg { name, value, span });
            if *self.peek() == Tok::Comma {
                self.bump();
            } else {
                break;
            }
        }
        self.expect(&Tok::RParen, "to close the argument list")?;
        Ok(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_assignment_pipeline() {
        let p = parse(
            "intro = city\n  | trim(12.4s, 17.4s)\n  | fade_out(1.5s)\ntimeline(intro, gap(1s))\n",
        )
        .unwrap();
        assert_eq!(p.stmts.len(), 2);
        match &p.stmts[0].kind {
            StmtKind::Assign { name, expr } => {
                assert_eq!(name, "intro");
                match &expr.kind {
                    ExprKind::Pipe { op, base } => {
                        assert_eq!(op.name, "fade_out");
                        assert!(matches!(base.kind, ExprKind::Pipe { .. }));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn precedence_and_tuples() {
        let plus = parse("x = +0.5s\ny = 2s + +1s").unwrap();
        match &plus.stmts[0].kind {
            StmtKind::Assign { expr, .. } => {
                assert!(matches!(expr.kind, ExprKind::Num { .. }), "{expr:?}")
            }
            other => panic!("{other:?}"),
        }
        let p = parse("x = 1s + 2 * 3s - 1s\nsize = (1920, 1080)\nm = op | mute").unwrap();
        match &p.stmts[0].kind {
            StmtKind::Assign { expr, .. } => {
                assert!(matches!(expr.kind, ExprKind::Binary { op: BinOp::Sub, .. }))
            }
            other => panic!("{other:?}"),
        }
        match &p.stmts[1].kind {
            StmtKind::Assign { expr, .. } => {
                assert!(matches!(&expr.kind, ExprKind::List(v) if v.len() == 2))
            }
            other => panic!("{other:?}"),
        }
        match &p.stmts[2].kind {
            StmtKind::Assign { expr, .. } => {
                assert!(matches!(&expr.kind, ExprKind::Pipe { op, .. } if op.args.is_empty()))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn error_locations() {
        let e = parse("a = trim(1s 2s)").unwrap_err();
        assert_eq!((e.span.line, e.span.col), (1, 13));
        let e = parse("a = b\nc = | x").unwrap_err();
        assert_eq!(e.span.line, 2);
        assert!(
            parse("f(a=1, 2)")
                .unwrap_err()
                .message
                .contains("positional argument after")
        );
        assert!(parse("a =").unwrap_err().message.contains("missing value"));
        assert!(parse("a b").unwrap_err().message.contains("one per line"));
        let deep = format!("x = {}1{}", "(".repeat(100), ")".repeat(100));
        assert!(parse(&deep).unwrap_err().message.contains("nested deeper"));
    }
}
