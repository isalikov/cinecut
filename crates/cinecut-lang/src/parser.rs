//! Recursive-descent parser: tokens -> `Program`.
//!
//! ```text
//! program  := (stmt NEWLINE)*
//! stmt     := IDENT '=' expr | expr
//! expr     := sum ('|' IDENT args?)*
//! sum      := term (('+'|'-') term)*
//! term     := unary (('*'|'/') unary)*
//! unary    := '-' unary | atom
//! atom     := NUM | CLOCK | STRING | 'true' | 'false' | IDENT args? | list | '(' expr (',' expr)* ','? ')'
//! list     := '[' (expr (',' expr)* ','?)? ']'
//! args     := '(' (arg (',' arg)* ','?)? ')'
//! arg      := (IDENT '=')? expr
//! ```

use crate::ast::{Arg, BinOp, Call, Expr, ExprKind, Program, Span, Stmt, StmtKind};
use crate::error::LangError;
use crate::lexer::{Tok, tokenize};

const MAX_DEPTH: usize = 64;
pub const MAX_STATEMENTS: usize = 10_000;

pub fn parse(src: &str) -> Result<Program, LangError> {
    let toks = tokenize(src)?;
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
    };
    p.program()
}

struct Parser {
    toks: Vec<(Tok, Span)>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].0
    }

    fn peek_at(&self, k: usize) -> &Tok {
        &self.toks[(self.pos + k).min(self.toks.len() - 1)].0
    }

    fn span(&self) -> Span {
        self.toks[self.pos].1
    }

    fn bump(&mut self) -> (Tok, Span) {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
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

    fn program(&mut self) -> Result<Program, LangError> {
        let mut stmts = Vec::new();
        loop {
            while *self.peek() == Tok::Newline {
                self.bump();
            }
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
                other => {
                    let hint = if matches!(other, Tok::Ident(_) | Tok::Num { .. } | Tok::Str(_)) {
                        " (statements are one per line; did you forget a ',' or '|'?)"
                    } else {
                        ""
                    };
                    return Err(LangError::new(
                        self.span(),
                        format!("unexpected {} after statement{hint}", other.describe()),
                    ));
                }
            }
        }
        Ok(Program { stmts })
    }

    fn stmt(&mut self) -> Result<Stmt, LangError> {
        let span = self.span();
        if let (Tok::Ident(name), Tok::Eq) = (self.peek().clone(), self.peek_at(1).clone()) {
            self.bump();
            self.bump();
            if matches!(self.peek(), Tok::Newline | Tok::Eof) {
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

    fn expr(&mut self) -> Result<Expr, LangError> {
        self.enter()?;
        let mut base = self.sum()?;
        while *self.peek() == Tok::Pipe {
            self.bump();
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
        self.depth -= 1;
        Ok(base)
    }

    fn sum(&mut self) -> Result<Expr, LangError> {
        let mut lhs = self.term()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => return Ok(lhs),
            };
            let span = self.bump().1;
            let rhs = self.term()?;
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
    }

    fn term(&mut self) -> Result<Expr, LangError> {
        let mut lhs = self.unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => return Ok(lhs),
            };
            let span = self.bump().1;
            let rhs = self.unary()?;
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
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
        let (tok, span) = self.bump();
        let kind = match tok {
            Tok::Num { text, unit } => ExprKind::Num { text, unit },
            Tok::Clock(c) => ExprKind::Clock(c),
            Tok::Str(s) => ExprKind::Str(s),
            Tok::Ident(name) => match name.as_str() {
                "true" => ExprKind::Bool(true),
                "false" => ExprKind::Bool(false),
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
