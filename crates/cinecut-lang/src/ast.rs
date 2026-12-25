//! Cine-Pipe abstract syntax tree.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub line: u32,
    pub col: u32,
}

impl Span {
    pub fn new(line: u32, col: u32) -> Span {
        Span { line, col }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub stmts: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Assign {
        name: String,
        expr: Expr,
    },
    Expr(Expr),
    /// `effect name(params) { … }`.
    Effect(Box<EffectDecl>),
}

/// An effect definition as written. Spans are places in the text that was parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectDecl {
    pub name: String,
    pub name_span: Span,
    pub params: Vec<ParamDecl>,
    /// Locals and layers, one per line.
    pub body: Vec<Stmt>,
    /// The exact text from `effect` to the closing `}`.
    pub source: String,
}

/// `name` (required) or `name=default`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamDecl {
    pub name: String,
    pub span: Span,
    /// The default and its text as written.
    pub default: Option<(Expr, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    /// A node without children, left behind where a chain was taken apart.
    const LEAF: Expr = Expr {
        kind: ExprKind::Bool(false),
        span: Span { line: 0, col: 0 },
    };
}

/// A script may hold left chains of any length (`1 + 1 + …`, `c | f() | g()`), which nest one
/// node per operator. Dropping them by recursion could exhaust the stack, so chains are taken
/// apart in a loop; other nesting is bounded by `parser::MAX_DEPTH`.
impl Drop for Expr {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        detach(&mut self.kind, &mut stack);
        while let Some(mut e) = stack.pop() {
            detach(&mut e.kind, &mut stack);
        }
    }
}

/// Moves the children of `kind` that are chains themselves onto `stack`.
fn detach(kind: &mut ExprKind, stack: &mut Vec<Expr>) {
    let children = match kind {
        ExprKind::Binary { lhs, rhs, .. } => [Some(lhs), Some(rhs)],
        ExprKind::Pipe { base, .. } => [Some(base), None],
        ExprKind::Neg(x) | ExprKind::Not(x) => [Some(x), None],
        _ => [None, None],
    };
    for child in children.into_iter().flatten() {
        if matches!(
            child.kind,
            ExprKind::Binary { .. } | ExprKind::Pipe { .. } | ExprKind::Neg(_) | ExprKind::Not(_)
        ) {
            stack.push(std::mem::replace(&mut **child, Expr::LEAF));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    // The rest exist only inside effects.
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

impl BinOp {
    /// The operator as written.
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::And => "and",
            BinOp::Or => "or",
        }
    }

    /// Arithmetic, which scripts have too.
    pub fn is_arith(self) -> bool {
        matches!(self, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Num {
        text: String,
        unit: Option<String>,
    },
    Clock(String),
    Str(String),
    Bool(bool),
    Ident(String),
    List(Vec<Expr>),
    Call(Call),
    /// `base | op(args)`
    Pipe {
        base: Box<Expr>,
        op: Call,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Neg(Box<Expr>),
    /// `not x` (only inside effects).
    Not(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    pub args: Vec<Arg>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub name: Option<String>,
    pub value: Expr,
    pub span: Span,
}
