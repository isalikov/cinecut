//! From the tree of a definition (or of a drawing) to [`Inner`], with every check that needs no
//! frame: names, functions and their arguments, layers, files, unused parameters and locals.

use super::funcs::{self, Func, SPECIAL, Sig};
use super::ir::{Inner, Item, K, LayerDef, Node, Op, Pos, Source, Src, TNode, Template};
use super::template::{self, Piece};
use super::text::{TextMap, literal_map};
use super::value::{MAX_LIST, V};
use super::{Files, FontRef, Kind, Param};
use crate::ast::{BinOp, Call, EffectDecl, Expr, ExprKind, Span, StmtKind};
use crate::error::{LangError, suggest};
use crate::eval::parse_clock;
use cinecut_model::fx::{ImageFile, LutFile};
use cinecut_model::text::{FaceChoice, FontFile};
use std::collections::BTreeMap;
use std::sync::Arc;

/// A failure while compiling or running, at a place of the effect.
#[derive(Debug)]
pub(crate) struct Fail {
    pub pos: Pos,
    pub msg: String,
    /// The argument of the call it is about.
    pub arg: Option<String>,
}

impl Fail {
    pub(crate) fn at(pos: Pos, msg: impl Into<String>) -> Box<Fail> {
        Box::new(Fail {
            pos,
            msg: msg.into(),
            arg: None,
        })
    }

    /// The failure as one about the argument `name` of the call.
    fn about(mut self: Box<Fail>, name: &str) -> Box<Fail> {
        self.arg = Some(name.to_string());
        self
    }
}

pub(crate) type R<T> = Result<T, Box<Fail>>;

pub(crate) fn fail<T>(pos: Pos, msg: impl Into<String>) -> R<T> {
    Err(Fail::at(pos, msg))
}

/// Names every effect has.
const BUILTIN: &[&str] = &["t", "dur", "p", "frame", "fps", "w", "h", "pi"];
/// Names that depend on the frame, which defaults cannot use.
const TIMED: &[&str] = &["t", "p", "frame"];
/// Words of the language and of templates.
const WORDS: &[&str] = &[
    "true", "false", "and", "or", "not", "picture", "for", "in", "if", "else", "end",
];

/// Operations on layers: name and parameters. P12.6 adds more.
/// Whether `name` is a word, a name, a function, a layer or an operation of the language of
/// effects (and so cannot name an effect).
pub(crate) fn is_reserved(name: &str) -> bool {
    BUILTIN.contains(&name)
        || WORDS.contains(&name)
        || matches!(name, "effect" | "draw" | "fill")
        || funcs::names().any(|f| f == name)
        || OPS.iter().any(|s| s.name == name)
}

pub(crate) const OPS: &[Sig] = &[
    Sig {
        name: "opacity",
        params: &["value"],
        required: 1,
        many: false,
        result: None,
    },
    Sig {
        name: "grade",
        params: &["exposure", "contrast", "saturation", "temp", "tint"],
        required: 0,
        many: false,
        result: None,
    },
    Sig {
        name: "lut",
        params: &["file", "mix"],
        required: 1,
        many: false,
        result: None,
    },
];

const FILL: Sig = Sig {
    name: "fill",
    params: &["color"],
    required: 1,
    many: false,
    result: None,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Param,
    Local,
    Name,
    Loop,
}

#[derive(Debug)]
struct Slot {
    name: String,
    pos: Pos,
    what: What,
    used: bool,
    kind: Option<Kind>,
}

pub(crate) struct Compiler<'a> {
    /// The text the places of the tree point into (for the text of inline templates).
    src: &'a str,
    files: &'a Files<'a>,
    names: Vec<Option<String>>,
    file: u16,
    scope: BTreeMap<String, u32>,
    slots: Vec<Slot>,
    /// Compiling the default of this parameter.
    default_of: Option<String>,
    /// Locals of the body, set later than the line being compiled.
    later: BTreeMap<String, Span>,
    uses_picture: bool,
    /// The pictures and fonts resolved so far, each once.
    images: Vec<ImageFile>,
    fonts: Vec<FontFile>,
    luts: Vec<LutFile>,
}

impl<'a> Compiler<'a> {
    pub(crate) fn new(src: &'a str, files: &'a Files<'a>, file: Option<&str>) -> Compiler<'a> {
        Compiler {
            src,
            files,
            names: vec![file.map(String::from)],
            file: 0,
            scope: BTreeMap::new(),
            slots: Vec::new(),
            default_of: None,
            later: BTreeMap::new(),
            uses_picture: false,
            images: Vec::new(),
            fonts: Vec::new(),
            luts: Vec::new(),
        }
    }

    pub(crate) fn file_names(&self) -> &[Option<String>] {
        &self.names
    }

    fn pos(&self, span: Span) -> Pos {
        Pos {
            file: self.file,
            span,
        }
    }

    /// A definition.
    pub(crate) fn effect(&mut self, def: &EffectDecl) -> R<Inner> {
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        let mut kinds = Vec::new();
        for s in &def.body {
            if let StmtKind::Assign { name, .. } = &s.kind {
                self.later.entry(name.clone()).or_insert(s.span);
            }
        }
        for p in &def.params {
            let pos = self.pos(p.span);
            self.check_name(&p.name, pos, "parameter")?;
            if self.scope.contains_key(&p.name) {
                return fail(pos, format!("parameter '{}' is given twice", p.name));
            }
            let (default, kind) = match &p.default {
                Some((e, _)) => {
                    self.default_of = Some(p.name.clone());
                    let n = self.expr(e)?;
                    self.default_of = None;
                    let kind = self.kind(&n);
                    (Some(n), kind)
                }
                None => (None, None),
            };
            self.bind(&p.name, pos, What::Param, kind);
            params.push(Param {
                name: p.name.clone(),
                default: p.default.as_ref().map(|d| d.1.clone()),
                kind,
            });
            defaults.push(default);
            kinds.push(kind);
        }
        let mut items = Vec::new();
        for s in &def.body {
            let pos = self.pos(s.span);
            match &s.kind {
                StmtKind::Assign { name, expr } => {
                    if layer_head(expr).is_some() {
                        return fail(
                            pos,
                            "a layer cannot be given a name: write picture, draw(…) or fill(…) on a line of its own",
                        );
                    }
                    self.check_name(name, pos, "local")?;
                    if let Some(&slot) = self.scope.get(name) {
                        let s = &self.slots[slot as usize];
                        return fail(
                            pos,
                            match s.what {
                                What::Param => format!("'{name}' is already a parameter"),
                                _ => format!(
                                    "'{name}' is already set (line {}); a name is set once",
                                    s.pos.span
                                ),
                            },
                        );
                    }
                    let n = self.expr(expr)?;
                    self.later.remove(name);
                    let slot = self.bind(name, pos, What::Local, None);
                    items.push(Item::Local(slot, n));
                }
                StmtKind::Expr(expr) => items.push(Item::Layer(self.layer(expr, pos)?)),
                StmtKind::Effect(_) => {
                    return fail(pos, "an effect cannot be defined inside another effect");
                }
            }
        }
        if !items.iter().any(|i| matches!(i, Item::Layer(_))) {
            return fail(
                self.pos(def.name_span),
                format!(
                    "effect {} has no layer: add a line with picture, draw(…) or fill(…)",
                    def.name
                ),
            );
        }
        self.unused()?;
        Ok(Inner {
            name: def.name.clone(),
            params,
            defaults,
            kinds,
            items,
            slots: self.slots.len(),
            uses_picture: self.uses_picture,
            files: self.names.clone(),
            images: std::mem::take(&mut self.images),
            fonts: std::mem::take(&mut self.fonts),
            luts: std::mem::take(&mut self.luts),
        })
    }

    /// The one-layer effect of a drawing: `names` are required parameters.
    pub(crate) fn drawing(
        &mut self,
        svg: &str,
        map: Option<TextMap>,
        file: Option<&str>,
        names: &[&str],
    ) -> R<Inner> {
        let mut params = Vec::new();
        // Errors about the names are about the arguments of the call.
        for name in names {
            let pos = self.pos(Span::new(1, 1));
            self.check_name(name, pos, "argument")
                .map_err(|e| e.about(name))?;
            if self.scope.contains_key(*name) {
                return fail(pos, format!("'{name}' is given twice")).map_err(|e| e.about(name));
            }
            self.bind(name, pos, What::Param, None);
            params.push(Param {
                name: name.to_string(),
                default: None,
                kind: None,
            });
        }
        let source = Source {
            text: svg.to_string(),
            map: map.unwrap_or_else(|| TextMap::plain(svg, Span::new(1, 1))),
            file: file.map(String::from),
        };
        let tpl = self.template(source, 0)?;
        for s in &self.slots[..names.len()] {
            if !s.used {
                return fail(s.pos, format!("the drawing does not use '{}'", s.name))
                    .map_err(|e| e.about(&s.name));
            }
        }
        let layer = LayerDef {
            src: Src::Draw {
                tpl,
                names: Vec::new(),
            },
            ops: Vec::new(),
            pos: self.pos(Span::new(1, 1)),
        };
        self.unused()?;
        let kinds = vec![None; params.len()];
        Ok(Inner {
            name: file.unwrap_or("draw").to_string(),
            defaults: params.iter().map(|_| None).collect(),
            params,
            kinds,
            items: vec![Item::Layer(layer)],
            slots: self.slots.len(),
            uses_picture: false,
            files: self.names.clone(),
            images: std::mem::take(&mut self.images),
            fonts: std::mem::take(&mut self.fonts),
            luts: std::mem::take(&mut self.luts),
        })
    }

    /// Parameters and locals that nothing uses.
    fn unused(&self) -> R<()> {
        for s in &self.slots {
            if s.used {
                continue;
            }
            match s.what {
                What::Param => {
                    return fail(s.pos, format!("parameter '{}' is not used", s.name));
                }
                What::Local => return fail(s.pos, format!("'{}' is set but not used", s.name)),
                What::Name | What::Loop => {}
            }
        }
        Ok(())
    }

    fn check_name(&self, name: &str, pos: Pos, what: &str) -> R<()> {
        if BUILTIN.contains(&name) {
            return fail(
                pos,
                format!("'{name}' is a name every effect has; choose another {what} name"),
            );
        }
        if WORDS.contains(&name) {
            return fail(
                pos,
                format!("'{name}' is a word of the language; choose another {what} name"),
            );
        }
        Ok(())
    }

    fn bind(&mut self, name: &str, pos: Pos, what: What, kind: Option<Kind>) -> u32 {
        let slot = self.slots.len() as u32;
        self.slots.push(Slot {
            name: name.to_string(),
            pos,
            what,
            used: false,
            kind,
        });
        self.scope.insert(name.to_string(), slot);
        slot
    }

    /// A line that is a layer: its source and operations.
    fn layer(&mut self, e: &Expr, pos: Pos) -> R<LayerDef> {
        let mut ops: Vec<&Call> = Vec::new();
        let mut base = e;
        while let ExprKind::Pipe { base: b, op } = &base.kind {
            ops.push(op);
            base = b;
        }
        ops.reverse();
        let src = match &base.kind {
            ExprKind::Ident(n) if n == "picture" => {
                self.uses_picture = true;
                Src::Picture
            }
            ExprKind::Call(c) if c.name == "picture" => {
                return fail(self.pos(c.span), "picture takes no arguments");
            }
            ExprKind::Call(c) if c.name == "draw" => self.draw(c)?,
            ExprKind::Call(c) if c.name == "fill" => {
                let args = self.args(c, &FILL)?;
                match args.into_iter().next().flatten() {
                    Some(color) => Src::Fill(color),
                    None => return fail(self.pos(c.span), "fill() needs the argument 'color'"),
                }
            }
            _ => {
                return fail(
                    pos,
                    "this line is not a layer: a line in an effect is picture, draw(…) or fill(…), each with | operations, or name = value",
                );
            }
        };
        let mut out = Vec::new();
        for op in ops {
            out.push(self.op(op)?);
        }
        Ok(LayerDef { src, ops: out, pos })
    }

    fn op(&mut self, c: &Call) -> R<Op> {
        let pos = self.pos(c.span);
        let Some(sig) = OPS.iter().find(|s| s.name == c.name) else {
            let names: Vec<&str> = OPS.iter().map(|s| s.name).collect();
            return fail(
                pos,
                format!(
                    "unknown operation '{}' on a layer{}; layers take {}",
                    c.name,
                    hint(&c.name, names.iter().copied()),
                    names.join(", ")
                ),
            );
        };
        if sig.name == "lut" {
            let given = self.given(c, sig)?;
            let file = literal(given[0], "lut()", "the .cube file", pos)?;
            let lut = self.files.luts.get(&file.0).ok_or_else(|| {
                Fail::at(
                    self.pos(file.1),
                    format!("the LUT file '{}' is not loaded", file.0),
                )
            })?;
            let lut = lut.clone();
            let mix = self.arg_at(c, given[1])?;
            self.numeric(&mix, "mix")?;
            if !self.luts.contains(&lut) {
                self.luts.push(lut.clone());
            }
            return Ok(Op::Lut(Arc::new(lut), mix));
        }
        let given = self.given(c, sig)?;
        let mut args = Vec::new();
        for (e, name) in given.into_iter().zip(sig.params) {
            let v = self.arg_at(c, e)?;
            self.numeric(
                &v,
                if sig.name == "opacity" {
                    "opacity"
                } else {
                    name
                },
            )?;
            args.push(v);
        }
        Ok(match sig.name {
            "opacity" => match args.pop().flatten() {
                Some(n) => Op::Opacity(n),
                None => return fail(pos, "opacity() needs the argument 'value'"),
            },
            _ => {
                let mut it = args.into_iter();
                Op::Grade(Box::new(std::array::from_fn(|_| it.next().flatten())))
            }
        })
    }

    /// A value of an operation that is known not to be a number is an error now, not at a frame.
    fn numeric(&self, v: &Option<(Node, Pos)>, what: &str) -> R<()> {
        if let Some((n, at)) = v
            && let Some(kind) = self.kind(n)
            && !matches!(kind, Kind::Number | Kind::Bool)
        {
            return fail(
                *at,
                format!("{what} must be a number, got {}", super::value::a(kind)),
            );
        }
        Ok(())
    }

    /// A value given to an operation, with the place of the argument for errors about it.
    fn arg_at(&mut self, c: &Call, e: Option<&Expr>) -> R<Option<(Node, Pos)>> {
        let Some(e) = e else { return Ok(None) };
        let span = c
            .args
            .iter()
            .find(|a| std::ptr::eq(&a.value, e))
            .map_or(e.span, |a| a.span);
        Ok(Some((self.expr(e)?, self.pos(span))))
    }

    /// `draw(TEMPLATE, name=value…)`.
    fn draw(&mut self, c: &Call) -> R<Src> {
        let pos = self.pos(c.span);
        let form = "draw() takes the drawing (inline SVG that starts with '<', or the path of an SVG file) and then named values: draw(\"card.svg\", title=label)";
        let Some(first) = c.args.first().filter(|a| a.name.is_none()) else {
            return fail(pos, form);
        };
        let ExprKind::Str(text) = &first.value.kind else {
            return fail(self.pos(first.span), form);
        };
        let mut names = Vec::new();
        for a in &c.args[1..] {
            let apos = self.pos(a.span);
            let Some(name) = &a.name else {
                return fail(apos, form);
            };
            self.check_name(name, apos, "value")?;
            if names.iter().any(|(n, _, _)| n == name) {
                return fail(apos, format!("draw(): '{name}' is given twice"));
            }
            let n = self.expr(&a.value)?;
            names.push((name.clone(), apos, n));
        }
        let inline = text.trim_start().starts_with('<');
        let (source, file) = if inline {
            let map = literal_map(self.src, first.value.span, text);
            let source = Source {
                text: text.clone(),
                map,
                file: self.names[self.file as usize].clone(),
            };
            (source, self.file)
        } else {
            let Some(content) = self.files.drawings.get(text) else {
                return fail(
                    self.pos(first.value.span),
                    format!("the drawing file '{text}' is not loaded"),
                );
            };
            let file = match self.names.iter().position(|n| n.as_deref() == Some(text)) {
                Some(i) => i as u16,
                None => {
                    self.names.push(Some(text.clone()));
                    (self.names.len() - 1) as u16
                }
            };
            let source = Source {
                text: content.clone(),
                map: TextMap::plain(content, Span::new(1, 1)),
                file: Some(text.clone()),
            };
            (source, file)
        };
        // Inside the template a named value hides a parameter or local of the same name
        // (`draw("card.svg", title=upper(title))`).
        let mut slots = Vec::new();
        let mut hidden = Vec::new();
        for (name, apos, n) in names {
            hidden.push((name.clone(), self.scope.get(&name).copied()));
            let slot = self.bind(&name, apos, What::Name, self.kind(&n));
            slots.push((slot, n));
        }
        let outer = self.file;
        let tpl = self.template(source, file);
        self.file = outer;
        for (name, old) in hidden {
            match old {
                Some(slot) => self.scope.insert(name, slot),
                None => self.scope.remove(&name),
            };
        }
        let tpl = tpl?;
        for (slot, _) in &slots {
            let s = &self.slots[*slot as usize];
            if !s.used {
                return fail(s.pos, format!("the drawing does not use '{}'", s.name));
            }
        }
        Ok(Src::Draw { tpl, names: slots })
    }

    fn template(&mut self, source: Source, file: u16) -> R<Template> {
        self.file = file;
        let pieces = template::parse(&source.text, &source.map).map_err(|e| self.lang(e))?;
        let nodes = self.pieces(&pieces)?;
        Ok(Template {
            source: Arc::new(source),
            file,
            nodes,
        })
    }

    fn lang(&self, e: LangError) -> Box<Fail> {
        Fail::at(self.pos(e.span), e.message)
    }

    fn pieces(&mut self, pieces: &[Piece]) -> R<Vec<TNode>> {
        let mut out = Vec::with_capacity(pieces.len());
        for p in pieces {
            out.push(match p {
                Piece::Text { from, to } => TNode::Text(*from, *to),
                Piece::Brace { brace, at } => TNode::Brace(*brace, *at),
                Piece::Put { expr, at } => TNode::Put(self.expr(expr)?, *at),
                Piece::If {
                    cond, then, other, ..
                } => TNode::If {
                    cond: self.expr(cond)?,
                    then: self.pieces(then)?,
                    other: self.pieces(other)?,
                },
                Piece::For {
                    index,
                    item,
                    list,
                    body,
                    ..
                } => {
                    let list = self.expr(list)?;
                    let mut bound = Vec::new();
                    for (name, span) in index.iter().chain(std::iter::once(item)) {
                        let pos = self.pos(*span);
                        self.check_name(name, pos, "loop")?;
                        if self.scope.contains_key(name) {
                            return fail(
                                pos,
                                format!("'{name}' is already a name here; give the loop variable another name"),
                            );
                        }
                        bound.push(self.bind(name, pos, What::Loop, None));
                    }
                    let body = self.pieces(body);
                    for slot in &bound {
                        let name = self.slots[*slot as usize].name.clone();
                        self.scope.remove(&name);
                    }
                    let (index, item) = match bound[..] {
                        [i, x] => (Some(i), x),
                        [x] => (None, x),
                        _ => return fail(self.pos(Span::default()), "internal: loop names"),
                    };
                    TNode::For {
                        index,
                        item,
                        list,
                        body: body?,
                    }
                }
            });
        }
        Ok(out)
    }

    /// A value.
    pub(crate) fn expr(&mut self, e: &Expr) -> R<Node> {
        let pos = self.pos(e.span);
        let k = match &e.kind {
            ExprKind::Num { text, unit } => literal_num(text, unit.as_deref(), pos)?,
            ExprKind::Clock(c) => match parse_clock(c) {
                Ok(t) => K::Const(V::Num(t.as_secs_f64())),
                Err(m) => return fail(pos, m),
            },
            ExprKind::Str(s) => K::Const(V::Text(s.as_str().into())),
            ExprKind::Bool(b) => K::Const(V::Bool(*b)),
            ExprKind::Ident(name) => self.name(name, pos)?,
            ExprKind::List(items) => {
                if items.len() > MAX_LIST {
                    return fail(pos, format!("list longer than {MAX_LIST} items"));
                }
                K::List(items.iter().map(|x| self.expr(x)).collect::<R<Vec<_>>>()?)
            }
            ExprKind::Neg(x) => K::Neg(Box::new(self.expr(x)?)),
            ExprKind::Not(x) => K::Not(Box::new(self.expr(x)?)),
            ExprKind::Binary { op, lhs, rhs } => {
                K::Bin(*op, Box::new(self.expr(lhs)?), Box::new(self.expr(rhs)?))
            }
            ExprKind::Call(c) => self.call(c)?,
            ExprKind::Pipe { op, .. } => {
                return fail(
                    self.pos(op.span),
                    "'|' gives operations to layers; a value cannot be piped",
                );
            }
        };
        Ok(Node { k, pos })
    }

    fn name(&mut self, name: &str, pos: Pos) -> R<K> {
        if let Some(param) = &self.default_of {
            if TIMED.contains(&name) {
                return fail(
                    pos,
                    format!(
                        "the default of '{param}' cannot use '{name}': defaults are computed once, before the first frame"
                    ),
                );
            }
            if self.later.contains_key(name) {
                return fail(
                    pos,
                    format!("the default of '{param}' cannot use the local '{name}'"),
                );
            }
        }
        match name {
            "t" => return Ok(K::T),
            "dur" => return Ok(K::Dur),
            "p" => return Ok(K::P),
            "frame" => return Ok(K::Frame),
            "fps" => return Ok(K::Fps),
            "w" => return Ok(K::W),
            "h" => return Ok(K::H),
            "pi" => return Ok(K::Const(V::Num(std::f64::consts::PI))),
            "picture" => {
                return fail(
                    pos,
                    "'picture' is a layer, not a value: write it on a line of its own",
                );
            }
            _ => {}
        }
        if let Some(&slot) = self.scope.get(name) {
            self.slots[slot as usize].used = true;
            return Ok(K::Var(slot));
        }
        if let Some(at) = self.later.get(name) {
            return fail(
                pos,
                format!("'{name}' is used before it is set (line {at})"),
            );
        }
        let candidates: Vec<&str> = self
            .scope
            .keys()
            .map(String::as_str)
            .chain(BUILTIN.iter().copied())
            .collect();
        if funcs::names().any(|f| f == name) {
            return fail(
                pos,
                format!("unknown name '{name}' ('{name}' is a function: call it as {name}(...))"),
            );
        }
        fail(
            pos,
            format!("unknown name '{name}'{}", hint(name, candidates)),
        )
    }

    fn call(&mut self, c: &Call) -> R<K> {
        let pos = self.pos(c.span);
        match c.name.as_str() {
            "if" => {
                let args = self.args(c, &SPECIAL[0])?;
                let mut it = args.into_iter().flatten();
                return match (it.next(), it.next(), it.next()) {
                    (Some(a), Some(b), Some(d)) => Ok(K::If(Box::new([a, b, d]))),
                    _ => fail(pos, "if() takes a condition and two values"),
                };
            }
            "image" => {
                let given = self.given(c, &SPECIAL[1])?;
                let (path, span) = literal(given[0], "image()", "the file name", pos)?;
                return match self.files.images.get(&path) {
                    Some(f) => {
                        if !self.images.contains(f) {
                            self.images.push(f.clone());
                        }
                        Ok(K::Const(V::Image(Arc::new(f.clone()))))
                    }
                    None => fail(self.pos(span), format!("the image '{path}' is not loaded")),
                };
            }
            "font" => {
                let given = self.given(c, &SPECIAL[2])?;
                let r = font_ref(&given, pos)?;
                return match self.files.fonts.get(&r.0.key()) {
                    Some(f) => {
                        if !self.fonts.contains(f) {
                            self.fonts.push(f.clone());
                        }
                        Ok(K::Const(V::Font(Arc::new(f.clone()))))
                    }
                    None => fail(
                        self.pos(r.1),
                        format!("the font '{}' is not loaded", r.0.key()),
                    ),
                };
            }
            "picture" | "draw" | "fill" => {
                return fail(
                    pos,
                    format!("{}(…) makes a layer: write it on a line of its own", c.name),
                );
            }
            _ => {}
        }
        let Some((sig, f)) = funcs::find(&c.name) else {
            if OPS.iter().any(|s| s.name == c.name) {
                return fail(
                    pos,
                    format!(
                        "{}(…) is an operation on a layer: picture | {}(…)",
                        c.name, c.name
                    ),
                );
            }
            if self.scope.contains_key(&c.name) {
                return fail(pos, format!("'{}' is a value, not a function", c.name));
            }
            return fail(
                pos,
                format!(
                    "unknown function '{}'{}",
                    c.name,
                    hint(&c.name, funcs::names())
                ),
            );
        };
        if f.measures() && self.default_of.is_some() {
            return fail(
                pos,
                format!(
                    "a default cannot measure text with {}(): defaults are computed without fonts",
                    c.name
                ),
            );
        }
        if sig.many {
            if let Some(a) = c.args.iter().find(|a| a.name.is_some()) {
                return fail(
                    self.pos(a.span),
                    format!("{}() takes its values by position", c.name),
                );
            }
            if c.args.len() < sig.required {
                return fail(pos, format!("{}() needs at least one value", c.name));
            }
            let args = c
                .args
                .iter()
                .map(|a| self.expr(&a.value))
                .collect::<R<Vec<_>>>()?;
            return Ok(K::Many(*f, args));
        }
        let args = self.args(c, sig)?;
        if matches!(f, Func::Ease(_)) && args[1].is_some() != args[2].is_some() {
            return fail(
                pos,
                format!("{}() takes a progress x, or x, from and to", c.name),
            );
        }
        Ok(K::Call(*f, args))
    }

    /// The arguments of `c` in the order of `sig`, unchecked values.
    fn given<'e>(&self, c: &'e Call, sig: &Sig) -> R<Vec<Option<&'e Expr>>> {
        let mut out: Vec<Option<&Expr>> = vec![None; sig.params.len()];
        let mut positional = 0;
        for a in &c.args {
            let pos = self.pos(a.span);
            let at = match &a.name {
                None => {
                    if positional >= sig.params.len() {
                        return fail(
                            pos,
                            format!(
                                "{}() takes at most {} argument{}, got {}",
                                sig.name,
                                sig.params.len(),
                                if sig.params.len() == 1 { "" } else { "s" },
                                c.args.len()
                            ),
                        );
                    }
                    positional += 1;
                    positional - 1
                }
                Some(n) => match sig.params.iter().position(|p| p == n) {
                    Some(i) => i,
                    None => {
                        return fail(
                            pos,
                            format!(
                                "{}() has no argument '{n}'{}; it takes {}",
                                sig.name,
                                hint(n, sig.params.iter().copied()),
                                sig.params.join(", ")
                            ),
                        );
                    }
                },
            };
            if out[at].is_some() {
                return fail(
                    pos,
                    format!("{}(): '{}' is given twice", sig.name, sig.params[at]),
                );
            }
            out[at] = Some(&a.value);
        }
        if let Some(missing) = out[..sig.required].iter().position(Option::is_none) {
            return fail(
                self.pos(c.span),
                format!(
                    "{}() needs the argument '{}'",
                    sig.name, sig.params[missing]
                ),
            );
        }
        Ok(out)
    }

    /// The arguments of `c` in the order of `sig`, compiled.
    fn args(&mut self, c: &Call, sig: &Sig) -> R<Vec<Option<Node>>> {
        let given = self.given(c, sig)?;
        given
            .into_iter()
            .map(|e| e.map(|e| self.expr(e)).transpose())
            .collect()
    }

    /// The kind of a value, when it is known without computing it.
    pub(crate) fn kind(&self, n: &Node) -> Option<Kind> {
        match &n.k {
            K::Const(v) => Some(v.kind()),
            K::Frames(_) | K::T | K::Dur | K::P | K::Frame | K::Fps | K::W | K::H | K::Neg(_) => {
                Some(Kind::Number)
            }
            K::Var(s) => self.slots[*s as usize].kind,
            K::List(_) => Some(Kind::List),
            K::Not(_) => Some(Kind::Bool),
            K::Bin(op, a, b) => match op {
                BinOp::Add => match (self.kind(a), self.kind(b)) {
                    (Some(Kind::Text), _) | (_, Some(Kind::Text)) => Some(Kind::Text),
                    (Some(Kind::Number | Kind::Bool), Some(Kind::Number | Kind::Bool)) => {
                        Some(Kind::Number)
                    }
                    _ => None,
                },
                BinOp::Sub | BinOp::Mul | BinOp::Div => Some(Kind::Number),
                _ => Some(Kind::Bool),
            },
            K::If(abc) => {
                let (x, y) = (self.kind(&abc[1]), self.kind(&abc[2]));
                if x == y { x } else { None }
            }
            K::Call(f, args) => match f {
                Func::Slice => args[0].as_ref().and_then(|a| self.kind(a)),
                _ => funcs::FUNCS
                    .iter()
                    .find(|(_, g)| g == f)
                    .and_then(|(s, _)| s.result),
            },
            K::Many(f, _) => funcs::FUNCS
                .iter()
                .find(|(_, g)| g == f)
                .and_then(|(s, _)| s.result),
        }
    }
}

/// "Did you mean", only for candidates that keep more than half of the word (no `h` for `b`, no
/// `lut` for `blur`).
pub(crate) fn hint<'c>(word: &str, candidates: impl IntoIterator<Item = &'c str>) -> String {
    let list: Vec<&str> = candidates
        .into_iter()
        .filter(|c| 2 * crate::error::edit_distance(word, c) < word.chars().count())
        .collect();
    suggest(word, list)
}

/// Whether `e` is a layer: `picture`, `draw(…)` or `fill(…)`, maybe with operations.
fn layer_head(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Pipe { base, .. } => layer_head(base),
        ExprKind::Ident(n) if n == "picture" => Some("picture"),
        ExprKind::Call(c) if matches!(c.name.as_str(), "picture" | "draw" | "fill") => {
            Some(&c.name)
        }
        _ => None,
    }
}

/// A number literal: times are seconds.
fn literal_num(text: &str, unit: Option<&str>, pos: Pos) -> R<K> {
    let Ok(n) = text.parse::<f64>() else {
        return fail(pos, format!("invalid number '{text}'"));
    };
    Ok(K::Const(V::Num(match unit {
        None | Some("s" | "db") => n,
        Some("ms") => n / 1000.0,
        Some("min" | "m") => n * 60.0,
        Some("%") => n / 100.0,
        Some("f") => {
            if text.contains('.') {
                return fail(
                    pos,
                    format!("frame counts must be whole numbers, got '{text}f'"),
                );
            }
            return Ok(K::Frames(n));
        }
        Some(other) => {
            return fail(
                pos,
                format!("unknown unit '{other}' (use s, ms, f (frames), min or %)"),
            );
        }
    })))
}

/// A literal text argument: the files of a definition are known without running it.
fn literal(e: Option<&Expr>, call: &str, what: &str, pos: Pos) -> R<(String, Span)> {
    match e {
        Some(Expr {
            kind: ExprKind::Str(s),
            span,
        }) => Ok((s.clone(), *span)),
        Some(other) => fail(
            Pos {
                file: pos.file,
                span: other.span,
            },
            format!("{call} needs {what} as a literal text, e.g. \"name.ext\""),
        ),
        None => fail(pos, format!("{call} needs {what}")),
    }
}

/// `font("x.ttf", face=…)` as a reference, from its literal arguments.
fn font_ref(given: &[Option<&Expr>], pos: Pos) -> R<(FontRef, Span)> {
    let (path, span) = literal(given[0], "font()", "the font file", pos)?;
    let face = match given[1] {
        None => None,
        Some(Expr {
            kind: ExprKind::Str(s),
            ..
        }) => Some(FaceChoice::Name(s.clone())),
        Some(Expr {
            kind: ExprKind::Num { text, unit: None },
            span,
        }) => match text.parse::<u32>() {
            Ok(n) => Some(FaceChoice::Index(n)),
            Err(_) => {
                return fail(
                    Pos {
                        file: pos.file,
                        span: *span,
                    },
                    "face= is a whole number from 0 or a style name",
                );
            }
        },
        Some(other) => {
            return fail(
                Pos {
                    file: pos.file,
                    span: other.span,
                },
                "face= must be a literal: a whole number from 0 or a style name like \"Medium\"",
            );
        }
    };
    Ok((FontRef { path, face }, span))
}

/// The files a tree names (for [`super::files_of`]): `refs` collects them.
pub(crate) fn collect(e: &Expr, refs: &mut super::FileRefs) -> Result<(), LangError> {
    let pos = Pos::default();
    let lang = |f: Box<Fail>| LangError::new(f.pos.span, f.msg);
    match &e.kind {
        ExprKind::Call(c) => {
            match c.name.as_str() {
                "image" => {
                    let sig = &SPECIAL[1];
                    let given = given_of(c, sig).map_err(lang)?;
                    let (path, _) =
                        literal(given[0], "image()", "the file name", pos).map_err(lang)?;
                    refs.images.insert(path);
                }
                "font" => {
                    let sig = &SPECIAL[2];
                    let given = given_of(c, sig).map_err(lang)?;
                    let (r, _) = font_ref(&given, pos).map_err(lang)?;
                    refs.fonts.insert(r.key(), r);
                }
                _ => {}
            }
            for a in &c.args {
                collect(&a.value, refs)?;
            }
        }
        ExprKind::Pipe { base, op } => {
            collect(base, refs)?;
            for a in &op.args {
                collect(&a.value, refs)?;
            }
        }
        ExprKind::List(items) => {
            for x in items {
                collect(x, refs)?;
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect(lhs, refs)?;
            collect(rhs, refs)?;
        }
        ExprKind::Neg(x) | ExprKind::Not(x) => collect(x, refs)?,
        _ => {}
    }
    Ok(())
}

/// The file a `| lut(…)` names, its arguments read as the compiler reads them (for
/// [`super::files_of`]).
pub(crate) fn lut_of(c: &Call) -> Result<Option<String>, LangError> {
    let lang = |f: Box<Fail>| LangError::new(f.pos.span, f.msg);
    let Some(sig) = OPS.iter().find(|s| s.name == "lut") else {
        return Ok(None);
    };
    let given = given_of(c, sig).map_err(lang)?;
    let (path, _) = literal(given[0], "lut()", "the .cube file", Pos::default()).map_err(lang)?;
    Ok(Some(path))
}

/// [`Compiler::given`] without a compiler.
fn given_of<'e>(c: &'e Call, sig: &Sig) -> R<Vec<Option<&'e Expr>>> {
    let files = Files::default();
    Compiler::new("", &files, None).given(c, sig)
}
