//! Structured Circom evaluator.
//!
//! Parses Circom template bodies into a `Stmt`-typed AST and walks the
//! statements in order. All numbers are elements of the circuit's prime
//! field ([`crate::field`]). The result holds a step per executed line, a
//! value per assignment, and a component per template instantiation; the
//! tracer turns it into recorder calls.
//!
//! Scope: this evaluator handles the constructs exercised by the
//! shipped fixtures —
//!
//! * `var` declarations and reassignments,
//! * `signal {input,output,intermediate}` declarations,
//! * `<==`, `<--`, and `===` operators,
//! * `for (var i = init; i < N; i++) { ... }` (compile-time bounded),
//! * `if (cond) { ... } else { ... }` (cond on a `var`),
//! * arithmetic / comparison expressions over integer literals,
//! * `component name = Template(args);` and `name.signal <== expr;`
//!   wiring,
//! * member access `comp.signal` reading the wired sub-template's
//!   output value,
//! * `==>` / `-->`, `var x[N]`, `component c;`, `while`, integer
//!   `\` and array literals. `**` is left-associative. A definition
//!   that still cannot be parsed keeps its error until `main`
//!   reaches it.
//!
//! Anything outside this set is an error with file and line, never a
//! default value.

use std::collections::{HashMap, HashSet};

use num_bigint::BigUint;

use crate::field::Field;

// ---------------------------------------------------------------------------
// AST
// ---------------------------------------------------------------------------

/// Kind of a signal declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalKind {
    Input,
    Output,
    Intermediate,
}

/// Operator on the left of an `=`-shaped assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignOp {
    /// `var x = expr;` or `x = expr;` (compile-time `var` mutation).
    VarAssign,
    /// `x <== expr;` — assignment + constraint.
    SignalAssignConstrain,
    /// `x <-- expr;` — assignment without constraint.
    SignalAssign,
}

#[derive(Debug, Clone)]
pub enum Expr {
    /// Integer literal (positive only — unary minus is `Unary`).
    Int(BigUint),
    /// Plain identifier (variable or signal in scope).
    Ident(String),
    /// Member access `a.b` (typically `component.signal`).
    Member(Box<Expr>, String),
    /// Indexed access `a[i]`.
    Index(Box<Expr>, Box<Expr>),
    /// Binary operator on two sub-expressions.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// Unary operator on one sub-expression.
    Unary(UnaryOp, Box<Expr>),
    /// Conditional / ternary expression `cond ? then : else`.  Used by
    /// circomlib's IsZero pattern (`inv <-- in != 0 ? 1/in : 0;`).
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Parenthesised expression.
    Paren(Box<Expr>),
    /// Call expression: `Foo(args...)`.  Used for component/template
    /// instantiation but never appears in normal expressions in the
    /// shipped fixtures (instantiations are lifted to `ComponentDecl`).
    Call(String, Vec<Expr>),
    /// Array literal `[a, b, ...]`.
    Array(Vec<Expr>),
    /// `(a, b, ...)`: several outputs of an anonymous component, or the
    /// targets they are assigned to.
    Tuple(Vec<Expr>),
    /// Anonymous component `Template(args)(inputs)`; an input may be named,
    /// as in `Template(args)(a <== x)`.
    Anonymous {
        template: String,
        args: Vec<Expr>,
        inputs: Vec<(Option<String>, Expr)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    /// Circom `\` — quotient of integer division.
    IntDiv,
    Mod,
    Pow,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    /// `var x;` or `var x = expr;` or `var x[N];`.
    VarDecl {
        line: u32,
        name: String,
        init: Option<Expr>,
        dims: Vec<Expr>,
    },
    /// `signal x;` / `signal input x;` / `signal output x;`.  Optional
    /// dimensions for arrays, e.g. `signal x[3];`.
    SignalDecl {
        line: u32,
        name: String,
        kind: SignalKind,
        dims: Vec<Expr>,
    },
    /// `input BusName() var;` (Circom 2.2+ bus input declaration).
    /// The variable is bound to a `Value::Component`-shaped slot whose
    /// fields default to 0 (matching the witness calculator's default
    /// for unset inputs).  Field reads through `var.field` resolve via
    /// the existing `Expr::Member` path.
    InputBusDecl {
        line: u32,
        name: String,
        bus_type: String,
    },
    /// `lhs = expr;` or `lhs <== expr;` or `lhs <-- expr;`.
    Assign {
        line: u32,
        op: AssignOp,
        lhs: Expr,
        rhs: Expr,
    },
    /// `lhs === rhs;`.
    Constraint { line: u32, lhs: Expr, rhs: Expr },
    /// `if (cond) { then } else { else_block }`.
    If {
        line: u32,
        cond: Expr,
        then_block: Vec<Stmt>,
        else_block: Vec<Stmt>,
    },
    /// `for (init; cond; update) { body }`.
    For {
        line: u32,
        init: Box<Stmt>,
        cond: Expr,
        update: Box<Stmt>,
        body: Vec<Stmt>,
    },
    /// `while (cond) { body }`.
    While {
        line: u32,
        cond: Expr,
        body: Vec<Stmt>,
    },
    /// `component name = Template(args);`.
    ComponentDecl {
        line: u32,
        name: String,
        template: String,
        args: Vec<Expr>,
    },
    /// `component name;` — instantiated later by `name = Template(args);`.
    ComponentPlaceholder { line: u32, name: String },
    /// `component name[N];` — a component-array declaration, with each
    /// element instantiated separately (typically inside a for loop)
    /// via `name[i] = Template(args);`, a [`Stmt::Assign`].
    ComponentArrayDecl {
        line: u32,
        name: String,
        dims: Vec<Expr>,
    },
    /// Naked expression statement (e.g. `i++`).
    ExprStmt { line: u32, expr: Expr },
    /// `return expr;` (used for parsing for-loop update statements like
    /// `i++` which we model as an expression statement; this variant
    /// only appears for completeness).
    #[allow(dead_code)]
    Return { line: u32, value: Option<Expr> },
}

/// A parsed template definition.
#[derive(Debug, Clone)]
pub struct Template {
    pub name: String,
    /// File that declares this template. Empty when the parser was
    /// given source text without a path.
    pub file: std::path::PathBuf,
    /// 1-based source line of the `template` keyword.
    pub line: u32,
    /// Numeric / generic parameters declared in the template's header
    /// (e.g. `template T(N) { ... }` -> `["N"]`).  These bind into the
    /// `var` env when the template is evaluated.
    pub generic_params: Vec<String>,
    /// Statements inside the template body, in source order.
    pub body: Vec<Stmt>,
    /// Names of `signal input` declarations inside this template, in
    /// source order.  Mirrored from the body so callers don't have to
    /// re-walk it.
    pub input_signals: Vec<String>,
    /// Bus-typed input declarations (Circom 2.2+):
    ///   `input BusName() var;` -> `("var", "BusName")` pairs in source
    /// order.  Mirrored from the body's `Stmt::InputBusDecl` entries.
    pub input_buses: Vec<(String, String)>,
    /// Set when the template body could not be parsed. Raised only
    /// when evaluation reaches this definition.
    pub parse_error: Option<String>,
}

/// A parsed `function` definition (compile-time, no signals or
/// constraints).  Functions appear in the recorder's function table
/// distinct from templates — they have no input/output signals, never
/// touch the witness, and are called from `<==` RHS expressions or
/// from other functions.
#[derive(Debug, Clone)]
pub struct Function {
    pub name: String,
    /// File that declares this function.
    pub file: std::path::PathBuf,
    /// 1-based source line of the `function` keyword.
    pub line: u32,
    /// Formal parameters bound at call sites.
    pub params: Vec<String>,
    /// Body statements in source order; the last `return` carries the
    /// computed value back to the caller.
    pub body: Vec<Stmt>,
    /// Set when the function body could not be parsed. Raised only
    /// when a call reaches this definition.
    pub parse_error: Option<String>,
}

/// A parsed `bus NAME() { signal a; signal b; ... }` declaration
/// (Circom 2.2+ composite type).  Buses act as named records of
/// field-element signals that can be passed as a single `input`
/// parameter to a template.  The recorder surfaces a bus-typed input
/// arg as a `ValueRecord::Struct` whose `type_id` points at the
/// registered struct-kind type for `name`.
#[derive(Debug, Clone)]
pub struct Bus {
    pub name: String,
    /// File that declares this bus.
    pub file: std::path::PathBuf,
    /// 1-based source line of the `bus` keyword.
    pub line: u32,
    /// Field names declared inside the bus body, in source order.
    /// Only scalar `signal NAME;` fields are recognised — array fields
    /// and nested bus fields are not modelled by the recorder today.
    pub fields: Vec<String>,
}

/// The declaration `component main {public [...]} = Template(args);`.
#[derive(Debug, Clone)]
pub struct MainComponent {
    pub file: std::path::PathBuf,
    /// 1-based source line of the `component` keyword.
    pub line: u32,
    pub template: String,
    pub args: Vec<Expr>,
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    Ident(String),
    Int(BigUint),
    Str(String),
    Punct(String),
    Eof,
}

#[derive(Debug, Clone)]
struct LexedTok {
    tok: Tok,
    line: u32,
}

fn tokenize(src: &str) -> Vec<LexedTok> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1u32;
    while i < bytes.len() {
        let b = bytes[i];
        // Whitespace
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // String literal, used by `log("...")` and similar.
        if b == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            let text = std::str::from_utf8(&bytes[start..i.min(bytes.len())])
                .unwrap_or("")
                .to_string();
            if i < bytes.len() {
                i += 1;
            }
            out.push(LexedTok {
                tok: Tok::Str(text),
                line,
            });
            continue;
        }
        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            out.push(LexedTok {
                tok: Tok::Ident(std::str::from_utf8(&bytes[start..i]).unwrap().to_string()),
                line,
            });
            continue;
        }
        // Integer, decimal or hexadecimal
        if b.is_ascii_digit() {
            let hex = b == b'0' && bytes.get(i + 1) == Some(&b'x');
            let radix = if hex { 16 } else { 10 };
            let start = if hex { i + 2 } else { i };
            i = start;
            while i < bytes.len() && (bytes[i] as char).is_digit(radix) {
                i += 1;
            }
            out.push(LexedTok {
                tok: match BigUint::parse_bytes(&bytes[start..i], radix) {
                    Some(n) => Tok::Int(n),
                    None => Tok::Punct("0x".to_string()),
                },
                line,
            });
            continue;
        }
        // Multi-char punctuation (longest match first)
        let three = if i + 3 <= bytes.len() {
            std::str::from_utf8(&bytes[i..i + 3]).unwrap_or("")
        } else {
            ""
        };
        let two = if i + 2 <= bytes.len() {
            std::str::from_utf8(&bytes[i..i + 2]).unwrap_or("")
        } else {
            ""
        };
        if matches!(
            three,
            "<==" | "===" | "<--" | "==>" | "-->" | ">>=" | "<<=" | "**="
        ) {
            out.push(LexedTok {
                tok: Tok::Punct(three.to_string()),
                line,
            });
            i += 3;
            continue;
        }
        if matches!(
            two,
            "==" | "!="
                | "<="
                | ">="
                | "&&"
                | "||"
                | "<<"
                | ">>"
                | "++"
                | "--"
                | "+="
                | "-="
                | "*="
                | "/="
                | "\\="
                | "%="
                | "&="
                | "|="
                | "^="
                | "**"
        ) {
            out.push(LexedTok {
                tok: Tok::Punct(two.to_string()),
                line,
            });
            i += 2;
            continue;
        }
        // Single char
        out.push(LexedTok {
            tok: Tok::Punct((b as char).to_string()),
            line,
        });
        i += 1;
    }
    out.push(LexedTok {
        tok: Tok::Eof,
        line,
    });
    out
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

struct Parser {
    toks: Vec<LexedTok>,
    pos: usize,
    file: String,
}

impl Parser {
    fn with_file(toks: Vec<LexedTok>, file: String) -> Self {
        Self { toks, pos: 0, file }
    }

    fn err_here(&self, message: impl AsRef<str>) -> String {
        if self.file.is_empty() {
            format!("{} at line {}", message.as_ref(), self.peek_line())
        } else {
            format!("{}:{}: {}", self.file, self.peek_line(), message.as_ref())
        }
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_line(&self) -> u32 {
        self.toks[self.pos].line
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }
    fn bump(&mut self) -> LexedTok {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn eat_punct(&mut self, s: &str) -> bool {
        if let Tok::Punct(p) = self.peek() {
            if p == s {
                self.bump();
                return true;
            }
        }
        false
    }
    fn expect_punct(&mut self, s: &str) -> Result<(), String> {
        if self.eat_punct(s) {
            Ok(())
        } else {
            Err(self.err_here(format!("expected `{}`, got {:?}", s, self.peek())))
        }
    }
    fn eat_ident(&mut self, name: &str) -> bool {
        if let Tok::Ident(s) = self.peek() {
            if s == name {
                self.bump();
                return true;
            }
        }
        false
    }
    fn expect_ident(&mut self) -> Result<String, String> {
        if let Tok::Ident(s) = self.peek().clone() {
            self.bump();
            Ok(s)
        } else {
            Err(self.err_here(format!("expected identifier, got {:?}", self.peek())))
        }
    }

    // ---- Expression parser (Pratt-style) ----

    fn parse_expr(&mut self) -> Result<Expr, String> {
        // `parallel` only changes how the calculator is compiled.
        if matches!(self.peek_at(1), Tok::Ident(_)) {
            self.eat_ident("parallel");
        }
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_or()?;
        if self.eat_punct("?") {
            let then_branch = self.parse_ternary()?;
            self.expect_punct(":")?;
            let else_branch = self.parse_ternary()?;
            return Ok(Expr::Ternary(
                Box::new(cond),
                Box::new(then_branch),
                Box::new(else_branch),
            ));
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while let Tok::Punct(p) = self.peek() {
            if p == "||" {
                self.bump();
                let rhs = self.parse_and()?;
                lhs = Expr::Binary(BinOp::Or, Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }
    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_comparison()?;
        while let Tok::Punct(p) = self.peek() {
            if p == "&&" {
                self.bump();
                let rhs = self.parse_comparison()?;
                lhs = Expr::Binary(BinOp::And, Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }
    /// The comparisons share one level, below the bit operators: unlike in C,
    /// `x & 1 == 1` is `(x & 1) == 1` (`Expression10` in the compiler grammar).
    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_bitor()?;
        while let Tok::Punct(p) = self.peek() {
            let op = match p.as_str() {
                "==" => BinOp::Eq,
                "!=" => BinOp::Ne,
                "<" => BinOp::Lt,
                "<=" => BinOp::Le,
                ">" => BinOp::Gt,
                ">=" => BinOp::Ge,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_bitor()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse_bitor(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_bitxor()?;
        while let Tok::Punct(p) = self.peek() {
            if p == "|" {
                self.bump();
                let rhs = self.parse_bitxor()?;
                lhs = Expr::Binary(BinOp::BitOr, Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }
    fn parse_bitxor(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_bitand()?;
        while let Tok::Punct(p) = self.peek() {
            if p == "^" {
                self.bump();
                let rhs = self.parse_bitand()?;
                lhs = Expr::Binary(BinOp::BitXor, Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }
    fn parse_bitand(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_shift()?;
        while let Tok::Punct(p) = self.peek() {
            if p == "&" {
                self.bump();
                let rhs = self.parse_shift()?;
                lhs = Expr::Binary(BinOp::BitAnd, Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }
    fn parse_shift(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_add()?;
        while let Tok::Punct(p) = self.peek() {
            let op = match p.as_str() {
                "<<" => BinOp::Shl,
                ">>" => BinOp::Shr,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_add()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul()?;
        while let Tok::Punct(p) = self.peek() {
            let op = match p.as_str() {
                "+" => BinOp::Add,
                "-" => BinOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_pow()?;
        while let Tok::Punct(p) = self.peek() {
            let op = match p.as_str() {
                "*" => BinOp::Mul,
                "/" => BinOp::Div,
                "\\" => BinOp::IntDiv,
                "%" => BinOp::Mod,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_pow()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    /// `**` binds stronger than `*` and associates to the left, matching
    /// `Expression3` in the compiler grammar: `2 * 3 ** 2` is `2 * (3 ** 2)`,
    /// and `2 ** 3 ** 2` is `(2 ** 3) ** 2`.
    fn parse_pow(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        while matches!(self.peek(), Tok::Punct(p) if p == "**") {
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = Expr::Binary(BinOp::Pow, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse_unary(&mut self) -> Result<Expr, String> {
        if let Tok::Punct(p) = self.peek().clone() {
            if p == "-" {
                self.bump();
                let inner = self.parse_unary()?;
                return Ok(Expr::Unary(UnaryOp::Neg, Box::new(inner)));
            }
            if p == "!" {
                self.bump();
                let inner = self.parse_unary()?;
                return Ok(Expr::Unary(UnaryOp::Not, Box::new(inner)));
            }
            if p == "+" {
                self.bump();
                return self.parse_unary();
            }
        }
        self.parse_postfix()
    }
    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_primary()?;
        loop {
            if self.eat_punct(".") {
                let name = self.expect_ident()?;
                e = Expr::Member(Box::new(e), name);
            } else if self.eat_punct("[") {
                let idx = self.parse_expr()?;
                self.expect_punct("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else {
                break;
            }
        }
        Ok(e)
    }
    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.peek().clone() {
            Tok::Int(n) => {
                self.bump();
                Ok(Expr::Int(n))
            }
            Tok::Ident(name) => {
                self.bump();
                // Function call?
                if matches!(self.peek(), Tok::Punct(p) if p == "(") {
                    self.bump(); // (
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Tok::Punct(p) if p == ")") {
                        loop {
                            args.push(self.parse_expr()?);
                            if !self.eat_punct(",") {
                                break;
                            }
                        }
                    }
                    self.expect_punct(")")?;
                    if matches!(self.peek(), Tok::Punct(p) if p == "(") {
                        let inputs = self.parse_anonymous_inputs()?;
                        return Ok(Expr::Anonymous {
                            template: name,
                            args,
                            inputs,
                        });
                    }
                    return Ok(Expr::Call(name, args));
                }
                Ok(Expr::Ident(name))
            }
            Tok::Str(_) => {
                self.bump();
                Ok(Expr::Int(BigUint::ZERO))
            }
            Tok::Punct(p) if p == "(" => {
                self.bump();
                let e = self.parse_expr()?;
                if matches!(self.peek(), Tok::Punct(p) if p == ",") {
                    let mut items = vec![e];
                    while self.eat_punct(",") {
                        items.push(self.parse_expr()?);
                    }
                    self.expect_punct(")")?;
                    return Ok(Expr::Tuple(items));
                }
                self.expect_punct(")")?;
                Ok(Expr::Paren(Box::new(e)))
            }
            Tok::Punct(p) if p == "[" => {
                self.bump();
                let mut items = Vec::new();
                if !matches!(self.peek(), Tok::Punct(q) if q == "]") {
                    loop {
                        items.push(self.parse_expr()?);
                        if !self.eat_punct(",") {
                            break;
                        }
                    }
                }
                self.expect_punct("]")?;
                Ok(Expr::Array(items))
            }
            t => Err(self.err_here(format!("unexpected token {:?}", t))),
        }
    }

    /// The second argument list of an anonymous component.
    fn parse_anonymous_inputs(&mut self) -> Result<Vec<(Option<String>, Expr)>, String> {
        self.expect_punct("(")?;
        let mut inputs = Vec::new();
        while !matches!(self.peek(), Tok::Punct(p) if p == ")") {
            let named = matches!(self.peek_at(1), Tok::Punct(p) if p == "<==" || p == "<--");
            let name = if named {
                let name = self.expect_ident()?;
                self.bump();
                Some(name)
            } else {
                None
            };
            inputs.push((name, self.parse_expr()?));
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(")")?;
        Ok(inputs)
    }

    // ---- Statement parser ----

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect_punct("{")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek(), Tok::Punct(p) if p == "}") && !matches!(self.peek(), Tok::Eof)
        {
            stmts.extend(self.parse_stmt_list()?);
        }
        self.expect_punct("}")?;
        Ok(stmts)
    }

    fn parse_stmt_list(&mut self) -> Result<Vec<Stmt>, String> {
        if matches!(self.peek(), Tok::Ident(s) if s == "signal") {
            return self.parse_signal_decls();
        }
        if matches!(self.peek(), Tok::Ident(s) if s == "var") {
            return self.parse_var_decls();
        }
        if matches!(self.peek(), Tok::Ident(s) if s == "component") {
            return self.parse_component_decls();
        }
        Ok(vec![self.parse_stmt()?])
    }

    fn parse_var_decls(&mut self) -> Result<Vec<Stmt>, String> {
        let line = self.peek_line();
        self.expect_ident()?; // var
        let mut stmts = Vec::new();
        loop {
            let name = self.expect_ident()?;
            let mut dims = Vec::new();
            while self.eat_punct("[") {
                dims.push(self.parse_expr()?);
                self.expect_punct("]")?;
            }
            let init = if self.eat_punct("=") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            stmts.push(Stmt::VarDecl {
                line,
                name,
                init,
                dims,
            });
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(";")?;
        Ok(stmts)
    }

    /// `component a = T(1), b[2], c;`. The elements of an array and a
    /// component without a template get theirs later, by `b[0] = T(args);`.
    fn parse_component_decls(&mut self) -> Result<Vec<Stmt>, String> {
        let line = self.peek_line();
        self.expect_ident()?; // component
        let mut stmts = Vec::new();
        loop {
            let name = self.expect_ident()?;
            let mut dims = Vec::new();
            while self.eat_punct("[") {
                dims.push(self.parse_expr()?);
                self.expect_punct("]")?;
            }
            if !dims.is_empty() {
                stmts.push(Stmt::ComponentArrayDecl { line, name, dims });
            } else if self.eat_punct("=") {
                let Expr::Call(template, args) = self.parse_expr()? else {
                    return Err(self.err_here("expected `Template(args)`"));
                };
                stmts.push(Stmt::ComponentDecl {
                    line,
                    name,
                    template,
                    args,
                });
            } else {
                stmts.push(Stmt::ComponentPlaceholder { line, name });
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(";")?;
        Ok(stmts)
    }

    fn parse_signal_decls(&mut self) -> Result<Vec<Stmt>, String> {
        let line = self.peek_line();
        self.bump(); // signal
        let kind = if self.eat_ident("input") {
            SignalKind::Input
        } else if self.eat_ident("output") {
            SignalKind::Output
        } else {
            SignalKind::Intermediate
        };
        // Optional Circom 2.1+ signal tag block:
        // `signal input {tag} a;` or `signal output {tag} x <== ...;`.
        if self.eat_punct("{") {
            while !matches!(self.peek(), Tok::Punct(p) if p == "}")
                && !matches!(self.peek(), Tok::Eof)
            {
                self.bump();
            }
            self.eat_punct("}");
        }
        let mut stmts = Vec::new();
        loop {
            let name = self.expect_ident()?;
            let mut dims = Vec::new();
            while self.eat_punct("[") {
                dims.push(self.parse_expr()?);
                self.expect_punct("]")?;
            }
            stmts.push(Stmt::SignalDecl {
                line,
                name: name.clone(),
                kind: kind.clone(),
                dims,
            });
            let assign_op = if self.eat_punct("<==") {
                Some(AssignOp::SignalAssignConstrain)
            } else if self.eat_punct("<--") {
                Some(AssignOp::SignalAssign)
            } else if self.eat_punct("=") {
                Some(AssignOp::VarAssign)
            } else {
                None
            };
            if let Some(op) = assign_op {
                let rhs = self.parse_expr()?;
                stmts.push(Stmt::Assign {
                    line,
                    op,
                    lhs: Expr::Ident(name),
                    rhs,
                });
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(";")?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        let line = self.peek_line();
        // var declaration
        if self.eat_ident("var") {
            let name = self.expect_ident()?;
            let mut dims = Vec::new();
            while self.eat_punct("[") {
                dims.push(self.parse_expr()?);
                self.expect_punct("]")?;
            }
            let init = if self.eat_punct("=") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.expect_punct(";")?;
            return Ok(Stmt::VarDecl {
                line,
                name,
                init,
                dims,
            });
        }
        // bus-typed input declaration (Circom 2.2+):
        //   `input BusName() var;`
        // Recognised as a separate statement so the structured evaluator
        // can seed the variable as a Component-shaped value (matching
        // how `comp.signal` reads resolve via `Expr::Member`) and so the
        // tracer can surface the parameter as a `ValueRecord::Struct`
        // arg on the template's call_entry.
        //
        // We only consume the tokens when the *exact* `Ident "input"`,
        // `Ident TYPE`, `Punct "("`, `Punct ")"`, `Ident NAME`, `Punct ";"`
        // sequence is present; on any deviation we fall through and let
        // the existing parser paths handle it (so we don't accidentally
        // swallow `input` used as a regular identifier in pre-2.2 code).
        if let Tok::Ident(s) = self.peek() {
            if s == "input" {
                let saved_pos = self.pos;
                self.bump(); // input
                if let Tok::Ident(bus_type) = self.peek().clone() {
                    self.bump(); // BusName
                    if matches!(self.peek(), Tok::Punct(p) if p == "(") && {
                        // Peek one ahead manually to confirm `()` (no args).
                        let next = self.toks.get(self.pos + 1).map(|t| t.tok.clone());
                        matches!(next, Some(Tok::Punct(ref q)) if q == ")")
                    } {
                        self.bump(); // (
                        self.bump(); // )
                        if let Tok::Ident(var_name) = self.peek().clone() {
                            self.bump(); // var name
                            self.expect_punct(";")?;
                            return Ok(Stmt::InputBusDecl {
                                line,
                                name: var_name,
                                bus_type,
                            });
                        }
                    }
                }
                // Roll back — the token sequence didn't match the
                // bus-input shape, so let the generic expr-stmt fallback
                // handle whatever this is.
                self.pos = saved_pos;
            }
        }
        // signal declaration
        if let Tok::Ident(s) = self.peek() {
            if s == "signal" {
                self.bump(); // signal
                let kind = if self.eat_ident("input") {
                    SignalKind::Input
                } else if self.eat_ident("output") {
                    SignalKind::Output
                } else {
                    SignalKind::Intermediate
                };
                // Optional Circom 2.1+ signal tag block:
                // `signal input {tag} a;` or
                // `signal input {tag=value, other=expr} a;`.  Skip the
                // entire `{ ... }` block — the tracer surfaces tags via
                // its own source-level scan in `find_signal_tags`.
                if self.eat_punct("{") {
                    while !matches!(self.peek(), Tok::Punct(p) if p == "}")
                        && !matches!(self.peek(), Tok::Eof)
                    {
                        self.bump();
                    }
                    self.eat_punct("}");
                }
                let name = self.expect_ident()?;
                let mut dims = Vec::new();
                while self.eat_punct("[") {
                    dims.push(self.parse_expr()?);
                    self.expect_punct("]")?;
                }
                self.expect_punct(";")?;
                return Ok(Stmt::SignalDecl {
                    line,
                    name,
                    kind,
                    dims,
                });
            }
        }
        // if
        if self.eat_ident("if") {
            self.expect_punct("(")?;
            let cond = self.parse_expr()?;
            self.expect_punct(")")?;
            let then_block = if matches!(self.peek(), Tok::Punct(p) if p == "{") {
                self.parse_block()?
            } else {
                vec![self.parse_stmt()?]
            };
            let else_block = if self.eat_ident("else") {
                if matches!(self.peek(), Tok::Punct(p) if p == "{") {
                    self.parse_block()?
                } else {
                    vec![self.parse_stmt()?]
                }
            } else {
                Vec::new()
            };
            return Ok(Stmt::If {
                line,
                cond,
                then_block,
                else_block,
            });
        }
        // while
        if self.eat_ident("while") {
            self.expect_punct("(")?;
            let cond = self.parse_expr()?;
            self.expect_punct(")")?;
            let body = if matches!(self.peek(), Tok::Punct(p) if p == "{") {
                self.parse_block()?
            } else {
                vec![self.parse_stmt()?]
            };
            return Ok(Stmt::While { line, cond, body });
        }
        // for
        if self.eat_ident("for") {
            self.expect_punct("(")?;
            let init = self.parse_stmt()?;
            let cond = self.parse_expr()?;
            self.expect_punct(";")?;
            // The update is a single statement-shaped clause without a
            // trailing `;`, e.g. `i++` or `i = i + 1`.  Parse it
            // manually so we don't consume past the `)`.
            let update = self.parse_substitution()?;
            self.expect_punct(")")?;
            let body = if matches!(self.peek(), Tok::Punct(p) if p == "{") {
                self.parse_block()?
            } else {
                vec![self.parse_stmt()?]
            };
            return Ok(Stmt::For {
                line,
                init: Box::new(init),
                cond,
                update: Box::new(update),
                body,
            });
        }
        // `log(...)` is a witness-generation debug directive. The WASM
        // calculator emits the text; the evaluator only needs to accept
        // the statement so the surrounding template still parses.
        if self.eat_ident("log") {
            self.expect_punct("(")?;
            if !matches!(self.peek(), Tok::Punct(p) if p == ")") {
                loop {
                    let _ = self.parse_expr()?;
                    if !self.eat_punct(",") {
                        break;
                    }
                }
            }
            self.expect_punct(")")?;
            self.expect_punct(";")?;
            return Ok(Stmt::ExprStmt {
                line,
                expr: Expr::Int(BigUint::ZERO),
            });
        }
        // return (rare in template bodies but supported in function defs)
        if self.eat_ident("return") {
            let value = if !matches!(self.peek(), Tok::Punct(p) if p == ";") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.expect_punct(";")?;
            return Ok(Stmt::Return { line, value });
        }
        let stmt = self.parse_substitution()?;
        self.expect_punct(";")?;
        Ok(stmt)
    }

    /// An expression, or an assignment or constraint it begins, without the
    /// closing `;`.
    fn parse_substitution(&mut self) -> Result<Stmt, String> {
        let line = self.peek_line();
        let lhs = self.parse_expr()?;
        let Tok::Punct(p) = self.peek().clone() else {
            return Ok(Stmt::ExprStmt { line, expr: lhs });
        };
        let compound = match p.as_str() {
            "++" | "+=" => Some(BinOp::Add),
            "--" | "-=" => Some(BinOp::Sub),
            "*=" => Some(BinOp::Mul),
            "/=" => Some(BinOp::Div),
            "\\=" => Some(BinOp::IntDiv),
            "%=" => Some(BinOp::Mod),
            "**=" => Some(BinOp::Pow),
            "<<=" => Some(BinOp::Shl),
            ">>=" => Some(BinOp::Shr),
            "&=" => Some(BinOp::BitAnd),
            "|=" => Some(BinOp::BitOr),
            "^=" => Some(BinOp::BitXor),
            _ => None,
        };
        if let Some(op) = compound {
            // `x += e` is `x = x + e`, and `x++` is `x = x + 1`.
            self.bump();
            let operand = if p == "++" || p == "--" {
                Expr::Int(BigUint::from(1u8))
            } else {
                self.parse_expr()?
            };
            return Ok(Stmt::Assign {
                line,
                op: AssignOp::VarAssign,
                lhs: lhs.clone(),
                rhs: Expr::Binary(op, Box::new(lhs), Box::new(operand)),
            });
        }
        if p == "===" {
            self.bump();
            let rhs = self.parse_expr()?;
            return Ok(Stmt::Constraint { line, lhs, rhs });
        }
        // `a ==> b` is `b <== a`.
        let (op, reversed) = match p.as_str() {
            "=" => (AssignOp::VarAssign, false),
            "<==" => (AssignOp::SignalAssignConstrain, false),
            "<--" => (AssignOp::SignalAssign, false),
            "==>" => (AssignOp::SignalAssignConstrain, true),
            "-->" => (AssignOp::SignalAssign, true),
            _ => return Ok(Stmt::ExprStmt { line, expr: lhs }),
        };
        self.bump();
        let rhs = self.parse_expr()?;
        let (lhs, rhs) = if reversed { (rhs, lhs) } else { (lhs, rhs) };
        Ok(Stmt::Assign { line, op, lhs, rhs })
    }

    fn parse_function(&mut self) -> Result<Function, String> {
        // assumes `function` keyword already consumed
        let line = self.peek_line();
        let name = self.expect_ident()?;
        self.expect_punct("(")?;
        let mut params = Vec::new();
        if !matches!(self.peek(), Tok::Punct(p) if p == ")") {
            loop {
                params.push(self.expect_ident()?);
                if !self.eat_punct(",") {
                    break;
                }
            }
        }
        self.expect_punct(")")?;
        match self.parse_block() {
            Ok(body) => Ok(Function {
                name,
                file: std::path::PathBuf::from(&self.file),
                line,
                params,
                body,
                parse_error: None,
            }),
            Err(e) => {
                self.skip_definition_remainder();
                Ok(Function {
                    name,
                    file: std::path::PathBuf::from(&self.file),
                    line,
                    params,
                    body: Vec::new(),
                    parse_error: Some(e),
                })
            }
        }
    }

    fn parse_template(&mut self) -> Result<Template, String> {
        // assumes `template` keyword already consumed
        let line = self.peek_line();
        // `template custom NAME` (Circom 2.0.6+ pragma custom_templates)
        // and `template parallel NAME` (Circom 2.0+ parallel modifier)
        // — skip either modifier (or both) so the rest of the parser
        // still sees `NAME(...)`.  The tracer surfaces the `custom`
        // flag via `find_custom_templates` and the `parallel` flag via
        // `find_parallel_templates` (independent source-level scans).
        loop {
            match self.peek() {
                Tok::Ident(n) if n == "custom" || n == "parallel" => {
                    self.bump();
                }
                _ => break,
            }
        }
        let name = self.expect_ident()?;
        self.expect_punct("(")?;
        let mut generic_params = Vec::new();
        if !matches!(self.peek(), Tok::Punct(p) if p == ")") {
            loop {
                generic_params.push(self.expect_ident()?);
                if !self.eat_punct(",") {
                    break;
                }
            }
        }
        self.expect_punct(")")?;
        let (body, parse_error) = match self.parse_block() {
            Ok(body) => (body, None),
            Err(e) => {
                self.skip_definition_remainder();
                (Vec::new(), Some(e))
            }
        };
        let input_signals: Vec<String> = body
            .iter()
            .filter_map(|s| match s {
                Stmt::SignalDecl {
                    name,
                    kind: SignalKind::Input,
                    ..
                } => Some(name.clone()),
                _ => None,
            })
            .collect();
        let input_buses: Vec<(String, String)> = body
            .iter()
            .filter_map(|s| match s {
                Stmt::InputBusDecl { name, bus_type, .. } => Some((name.clone(), bus_type.clone())),
                _ => None,
            })
            .collect();
        Ok(Template {
            name,
            file: std::path::PathBuf::from(&self.file),
            line,
            generic_params,
            body,
            input_signals,
            input_buses,
            parse_error,
        })
    }

    fn skip_definition_remainder(&mut self) {
        let mut depth = 0i32;
        let mut seen_brace = false;
        loop {
            match self.peek().clone() {
                Tok::Eof => break,
                Tok::Punct(p) if p == "{" => {
                    seen_brace = true;
                    depth += 1;
                    self.bump();
                }
                Tok::Punct(p) if p == "}" => {
                    self.bump();
                    depth -= 1;
                    if seen_brace && depth <= 0 {
                        break;
                    }
                }
                Tok::Ident(name)
                    if !seen_brace
                        && matches!(
                            name.as_str(),
                            "template" | "function" | "pragma" | "include" | "component" | "bus"
                        ) =>
                {
                    break;
                }
                _ => {
                    self.bump();
                }
            }
        }
    }
}

/// Parse a Circom source file into its templates.  Skips top-level
/// `pragma`, top-level `include`, top-level `function`, and the
/// `component main = ...` declaration (those are handled separately).
pub fn parse_templates(src: &str) -> Vec<Template> {
    parse_program(src).0
}

/// Parse a Circom source file into its templates AND functions.
/// Returns `(templates, functions)` so callers can register both in
/// the recorder's function table and resolve `Expr::Call(f, args)`
/// references inside template / function bodies.
pub fn parse_program(src: &str) -> (Vec<Template>, Vec<Function>) {
    let (templates, functions, _) = parse_program_with_buses(src).unwrap_or_else(|e| panic!("{e}"));
    (templates, functions)
}

/// Like `parse_program`, but also returns the `bus` definitions
/// (Circom 2.2+ composite types).  Kept as a separate entry point so
/// the existing `parse_program` callers don't have to thread the
/// (currently empty for ~99% of fixtures) bus list through.
pub type ParsedProgram = (Vec<Template>, Vec<Function>, Vec<Bus>);

/// Find the main component of a source file.
pub fn parse_main_component(src: &str, file: &str) -> Result<Option<MainComponent>, String> {
    let mut parser = Parser::with_file(tokenize(src), file.to_string());
    let mut depth = 0usize;
    loop {
        match parser.peek() {
            Tok::Eof => return Ok(None),
            Tok::Punct(p) if p == "{" => depth += 1,
            Tok::Punct(p) if p == "}" => depth = depth.saturating_sub(1),
            Tok::Ident(word) if depth == 0 && word == "component" => break,
            _ => {}
        }
        parser.bump();
    }
    let line = parser.peek_line();
    parser.bump(); // component
    if !parser.eat_ident("main") {
        return Err(parser.err_here("expected `main`"));
    }
    if parser.eat_punct("{") {
        while !parser.eat_punct("}") {
            if matches!(parser.peek(), Tok::Eof) {
                return Err(parser.err_here("expected `}`"));
            }
            parser.bump();
        }
    }
    parser.expect_punct("=")?;
    let Expr::Call(template, args) = parser.parse_expr()? else {
        return Err(parser.err_here("expected `Template(args)`"));
    };
    parser.expect_punct(";")?;
    Ok(Some(MainComponent {
        file: file.into(),
        line,
        template,
        args,
    }))
}

pub fn parse_program_with_buses(src: &str) -> Result<ParsedProgram, String> {
    parse_program_in_file(src, "")
}

/// Parse one source file, tagging every definition with `file` and
/// reporting parse errors as `file:line: message`.
pub fn parse_program_in_file(src: &str, file: &str) -> Result<ParsedProgram, String> {
    let toks = tokenize(src);
    let mut parser = Parser::with_file(toks, file.to_string());
    let mut templates = Vec::new();
    let mut functions = Vec::new();
    let mut buses = Vec::new();
    loop {
        match parser.peek().clone() {
            Tok::Eof => break,
            Tok::Ident(name) if name == "bus" => {
                let line = parser.peek_line();
                parser.bump(); // bus
                               // Bus name.
                let bus_name = match parser.peek().clone() {
                    Tok::Ident(n) => {
                        parser.bump();
                        n
                    }
                    _ => continue,
                };
                // Optional `()` — buses can declare generic params but
                // the recorder only models the no-arg form today.
                if matches!(parser.peek(), Tok::Punct(p) if p == "(") {
                    let mut depth = 0i32;
                    loop {
                        match parser.peek().clone() {
                            Tok::Punct(p) if p == "(" => {
                                depth += 1;
                                parser.bump();
                            }
                            Tok::Punct(p) if p == ")" => {
                                depth -= 1;
                                parser.bump();
                                if depth <= 0 {
                                    break;
                                }
                            }
                            Tok::Eof => break,
                            _ => {
                                parser.bump();
                            }
                        }
                    }
                }
                // `{ signal X; signal Y; ... }` — collect each scalar
                // `signal NAME;` declaration as a field.  Anything more
                // complex (nested buses, array fields) is silently
                // skipped — the recorder doesn't model those today.
                let mut fields = Vec::new();
                if matches!(parser.peek(), Tok::Punct(p) if p == "{") {
                    parser.bump(); // {
                    let mut depth = 1i32;
                    while depth > 0 {
                        match parser.peek().clone() {
                            Tok::Eof => break,
                            Tok::Punct(p) if p == "{" => {
                                depth += 1;
                                parser.bump();
                            }
                            Tok::Punct(p) if p == "}" => {
                                depth -= 1;
                                parser.bump();
                            }
                            Tok::Ident(n) if n == "signal" && depth == 1 => {
                                parser.bump(); // signal
                                if let Tok::Ident(field_name) = parser.peek().clone() {
                                    parser.bump();
                                    fields.push(field_name);
                                    // Skip any trailing `[dim]` or other
                                    // tokens until `;`.
                                    while !matches!(parser.peek(), Tok::Punct(p) if p == ";")
                                        && !matches!(parser.peek(), Tok::Eof)
                                    {
                                        parser.bump();
                                    }
                                    parser.eat_punct(";");
                                }
                            }
                            _ => {
                                parser.bump();
                            }
                        }
                    }
                }
                buses.push(Bus {
                    name: bus_name,
                    file: std::path::PathBuf::from(&parser.file),
                    line,
                    fields,
                });
            }
            Tok::Ident(name) if name == "pragma" => {
                // Eat until ';'
                while !matches!(parser.peek(), Tok::Punct(p) if p == ";")
                    && !matches!(parser.peek(), Tok::Eof)
                {
                    parser.bump();
                }
                parser.eat_punct(";");
            }
            Tok::Ident(name) if name == "include" => {
                while !matches!(parser.peek(), Tok::Punct(p) if p == ";")
                    && !matches!(parser.peek(), Tok::Eof)
                {
                    parser.bump();
                }
                parser.eat_punct(";");
            }
            Tok::Ident(name) if name == "template" => {
                parser.bump();
                match parser.parse_template() {
                    Ok(t) => templates.push(t),
                    Err(e) => {
                        parser.skip_definition_remainder();
                        templates.push(Template {
                            name: format!("<unparsed@{e}>"),
                            file: std::path::PathBuf::from(&parser.file),
                            line: parser.peek_line(),
                            generic_params: Vec::new(),
                            body: Vec::new(),
                            input_signals: Vec::new(),
                            input_buses: Vec::new(),
                            parse_error: Some(e),
                        });
                    }
                }
            }
            Tok::Ident(name) if name == "function" => {
                parser.bump();
                match parser.parse_function() {
                    Ok(f) => functions.push(f),
                    Err(e) => {
                        parser.skip_definition_remainder();
                        functions.push(Function {
                            name: format!("<unparsed@{e}>"),
                            file: std::path::PathBuf::from(&parser.file),
                            line: parser.peek_line(),
                            params: Vec::new(),
                            body: Vec::new(),
                            parse_error: Some(e),
                        });
                    }
                }
            }
            Tok::Ident(name) if name == "component" => {
                // Top-level `component main = ...` — eat to `;`.
                while !matches!(parser.peek(), Tok::Punct(p) if p == ";")
                    && !matches!(parser.peek(), Tok::Eof)
                {
                    parser.bump();
                }
                parser.eat_punct(";");
            }
            other => {
                // Keep scanning so a construct outside any definition
                // does not hide later templates. The leftover token is
                // reported only if evaluation needs this file's main
                // template and it never appeared.
                let _ = other;
                parser.bump();
            }
        }
    }
    Ok((templates, functions, buses))
}

// ---------------------------------------------------------------------------
// Evaluator
// ---------------------------------------------------------------------------
//
// The evaluator runs the program once, in the order of Circom's own witness
// calculator: a component runs as soon as its last input signal is assigned,
// or where it is created when it has no inputs. All numbers are elements of
// the circuit's prime field. Whatever the evaluator cannot compute ends the
// evaluation with an error; it never stands in a default value.

/// A computed value carried in the evaluation environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Int(BigUint),
    /// A signal that has been declared but not yet assigned.
    Unset,
    Array(Vec<Value>),
    /// A bus-typed signal: its fields in declaration order.
    Bus {
        bus: String,
        fields: Vec<(String, Value)>,
    },
    /// What an anonymous component with several outputs returns, or a list
    /// of assignment targets.
    Tuple(Vec<Value>),
    /// `component c;` before it gets a template.
    EmptyComponent,
    /// A sub-component: an index into [`EvalResult::components`].
    Component(usize),
}

/// Every number inside `value`, named as in Circom's `.sym` file: `x`,
/// `x[1][0]`, `p.field`.
pub fn value_leaves(name: &str, value: &Value) -> Vec<(String, BigUint)> {
    let mut out = Vec::new();
    collect_leaves(name, value, &mut out);
    out
}

fn collect_leaves(name: &str, value: &Value, out: &mut Vec<(String, BigUint)>) {
    match value {
        Value::Int(n) => out.push((name.to_string(), n.clone())),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                collect_leaves(&format!("{name}[{i}]"), item, out);
            }
        }
        Value::Bus { fields, .. } => {
            for (field, item) in fields {
                collect_leaves(&format!("{name}.{field}"), item, out);
            }
        }
        Value::Unset | Value::Tuple(_) | Value::EmptyComponent | Value::Component(_) => {}
    }
}

/// How many scalars `value` holds.
pub fn leaf_count(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.iter().map(leaf_count).sum(),
        Value::Bus { fields, .. } => fields.iter().map(|(_, v)| leaf_count(v)).sum(),
        _ => 1,
    }
}

/// The recorded effect of evaluating a template.
#[derive(Debug, Clone)]
pub struct EvalEvent {
    pub line: u32,
    pub kind: EvalEventKind,
}

#[derive(Debug, Clone)]
pub enum EvalEventKind {
    /// A bare step at this line (no variable update).
    Step,
    /// A signal / variable update. `name` is the printable name (e.g.
    /// `total`, `add5.x`, `bits[3]`). `is_bool` is true when the signal is
    /// constrained to {0,1} by `signal * (signal - 1) === 0` and the value
    /// is one of the two; the recorder shows it as a `ValueRecord::Bool`.
    Variable {
        name: String,
        value: BigUint,
        is_bool: bool,
    },
    /// Component instantiation: `component` is its index in
    /// [`EvalResult::components`].
    ComponentEnter { component: usize },
    /// A `===` constraint or an `assert` that does not hold. It is the last
    /// event of the evaluation.
    ConstraintViolation { text: String },
}

/// Where the evaluation found a constraint or an assertion that does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub template: String,
    pub line: u32,
    pub text: String,
}

/// Why an evaluation ended before the end of the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Violation(Violation),
    /// Something the evaluator cannot compute, with file and line.
    Error(String),
}

/// One value given to one signal, under the signal's name in the `.sym` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedSignal {
    pub name: String,
    pub value: BigUint,
    pub line: u32,
}

/// Evaluation context for a program.
pub struct EvalContext<'a> {
    pub templates: &'a HashMap<String, Template>,
    /// The input signals of the main component.
    pub input_signals: HashMap<String, Value>,
    /// Template arguments (e.g. `Sub(N)` with N bound to 4).
    pub generic_args: Vec<Value>,
    pub functions: &'a HashMap<String, Function>,
    pub buses: &'a HashMap<String, Bus>,
    pub field: &'a Field,
}

/// One component of the evaluated circuit.
#[derive(Debug, Clone)]
pub struct Component {
    pub template: String,
    /// Name in the parent, e.g. `add5` or `subs[2]`.
    pub name: String,
    /// Full name as in the `.sym` file, e.g. `main.add5`. `None` inside an
    /// anonymous component, whose name the compiler makes up.
    pub path: Option<String>,
    pub args: Vec<Value>,
    /// Input signals in declaration order.
    pub inputs: Vec<String>,
    /// Output signals in declaration order.
    pub outputs: Vec<String>,
    /// Values of the input signals and, once it has run, the output signals.
    pub signals: HashMap<String, Value>,
    /// Input scalars that have no value yet.
    pub missing_inputs: usize,
    /// Whether the body has run to its end.
    pub finished: bool,
    /// Whether the body has been entered.
    pub started: bool,
    pub events: Vec<EvalEvent>,
}

/// Evaluation result of the main component.
pub struct EvalResult {
    pub events: Vec<EvalEvent>,
    /// Output signals of the main component, by leaf name.
    pub outputs: HashMap<String, BigUint>,
    /// Every component; index 0 is the main one, whose events moved to
    /// `events`.
    pub components: Vec<Component>,
    /// Every signal assignment, in execution order.
    pub assigned: Vec<AssignedSignal>,
    /// `None` when the program ran to its end.
    pub stop: Option<Stop>,
}

/// Scan a template body for `signal * (signal - 1) === 0` constraint
/// patterns and return the set of signal names so constrained.  This
/// is the canonical Boolean constraint used by circomlib's
/// comparator / IsZero / IsEqual templates — the recorder surfaces
/// such signals as `ValueRecord::Bool` rather than as generic
/// `ValueRecord::Int`.  Recognises both `s * (s - 1) === 0` and the
/// commuted form `(s - 1) * s === 0`.
pub fn collect_boolean_signals(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    walk_for_boolean(stmts, &mut out);
    out
}

fn walk_for_boolean(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        match s {
            Stmt::Constraint { lhs, rhs, .. } if is_literal(rhs, 0) => {
                if let Some(name) = bool_signal_from_mul_minus_one(lhs) {
                    out.insert(name);
                }
            }
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                walk_for_boolean(then_block, out);
                walk_for_boolean(else_block, out);
            }
            Stmt::For { body, .. } | Stmt::While { body, .. } => walk_for_boolean(body, out),
            _ => {}
        }
    }
}

fn strip_parens(e: &Expr) -> &Expr {
    match e {
        Expr::Paren(inner) => strip_parens(inner),
        other => other,
    }
}

fn is_literal(e: &Expr, value: u8) -> bool {
    matches!(strip_parens(e), Expr::Int(n) if *n == BigUint::from(value))
}

/// Match `s * (s - 1)` or `(s - 1) * s` and return `s`.
fn bool_signal_from_mul_minus_one(e: &Expr) -> Option<String> {
    let Expr::Binary(BinOp::Mul, l, r) = strip_parens(e) else {
        return None;
    };
    let minus_one = |e: &Expr| match strip_parens(e) {
        Expr::Binary(BinOp::Sub, a, b) if is_literal(b, 1) => match strip_parens(a) {
            Expr::Ident(name) => Some(name.clone()),
            _ => None,
        },
        _ => None,
    };
    let ident = |e: &Expr| match strip_parens(e) {
        Expr::Ident(name) => Some(name.clone()),
        _ => None,
    };
    let (signal, other) = match (ident(l), ident(r)) {
        (Some(name), None) => (name, minus_one(r)?),
        (None, Some(name)) => (name, minus_one(l)?),
        _ => return None,
    };
    (signal == other).then_some(signal)
}

/// Circuits and functions may nest deeply, and the evaluator recurses with
/// them; it runs on a thread of its own with this much stack.
const EVALUATOR_STACK: usize = 512 * 1024 * 1024;
const MAX_CALL_DEPTH: usize = 2_000;
/// Loop iterations in one evaluation. Circom unrolls every loop, so a circuit
/// that compiles stays far below it.
const MAX_ITERATIONS: usize = 50_000_000;
const MAX_ARRAY_SCALARS: usize = 1 << 26;

fn on_large_stack<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .stack_size(EVALUATOR_STACK)
            .spawn_scoped(scope, f)
            .expect("the evaluator thread starts");
        match worker.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// Evaluate a circuit whose main component is `template`.
pub fn evaluate_template(template: &Template, ctx: &EvalContext) -> EvalResult {
    on_large_stack(|| {
        let mut run = Interpreter::new(ctx);
        let stop = run.run_main(template).err();
        let mut components = run.components;
        let (events, outputs) = match components.first_mut() {
            Some(main) => (
                std::mem::take(&mut main.events),
                main.outputs
                    .iter()
                    .filter_map(|name| Some(value_leaves(name, main.signals.get(name)?)))
                    .flatten()
                    .collect(),
            ),
            None => (Vec::new(), HashMap::new()),
        };
        EvalResult {
            events,
            outputs,
            components,
            assigned: run.assigned,
            stop,
        }
    })
}

/// The input signals of a template with these arguments, in declaration
/// order, each with the shape of its value.
pub fn template_inputs(
    template: &Template,
    ctx: &EvalContext,
) -> Result<Vec<(String, Value)>, String> {
    on_large_stack(|| Interpreter::new(ctx).input_shapes(template, &ctx.generic_args)).map_err(
        |stop| match stop {
            Stop::Error(message) => message,
            Stop::Violation(v) => v.text,
        },
    )
}

/// The values of the arguments in `component main = T(args);`.
pub fn evaluate_main_args(main: &MainComponent, ctx: &EvalContext) -> Result<Vec<Value>, String> {
    on_large_stack(|| {
        let mut frame = Frame::new("main", &main.file);
        frame.line = main.line;
        let mut run = Interpreter::new(ctx);
        let args = main.args.iter().map(|e| run.eval(&mut frame, e));
        args.collect::<Result<Vec<_>, _>>()
    })
    .map_err(|stop| match stop {
        Stop::Error(message) => message,
        Stop::Violation(v) => v.text,
    })
}

/// Error if `value` holds a signal that has no value yet.
fn check_assigned(frame: &Frame, value: &Value) -> Result<(), Stop> {
    match value {
        Value::Unset => Err(frame.error("a signal is read before it has a value")),
        Value::Array(items) | Value::Tuple(items) => {
            items.iter().try_for_each(|v| check_assigned(frame, v))
        }
        Value::Bus { fields, .. } => fields
            .iter()
            .try_for_each(|(_, v)| check_assigned(frame, v)),
        Value::Int(_) => Ok(()),
        Value::EmptyComponent | Value::Component(_) => {
            Err(frame.error("a component is used as a value"))
        }
    }
}

/// The variables and events of one running template or function.
struct Frame {
    /// Template or function name.
    name: String,
    file: std::path::PathBuf,
    /// Line of the statement being executed.
    line: u32,
    scopes: Vec<HashMap<String, Value>>,
    /// Index of the running component; `None` in a function.
    component: Option<usize>,
    events: Vec<EvalEvent>,
}

impl Frame {
    fn new(name: &str, file: &std::path::Path) -> Self {
        Frame {
            name: name.to_string(),
            file: file.to_path_buf(),
            line: 0,
            scopes: vec![HashMap::new()],
            component: None,
            events: Vec::new(),
        }
    }

    fn error(&self, message: impl AsRef<str>) -> Stop {
        let message = message.as_ref();
        if self.file.as_os_str().is_empty() {
            Stop::Error(format!("line {}: {message}", self.line))
        } else {
            Stop::Error(format!("{}:{}: {message}", self.file.display(), self.line))
        }
    }

    fn push_event(&mut self, kind: EvalEventKind) {
        self.events.push(EvalEvent {
            line: self.line,
            kind,
        });
    }

    fn declare(&mut self, name: &str, value: Value) {
        self.scopes
            .last_mut()
            .expect("a frame has a scope")
            .insert(name.to_string(), value);
    }

    fn get(&self, name: &str) -> Option<&Value> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        self.scopes.iter_mut().rev().find_map(|s| s.get_mut(name))
    }
}

/// One step from a value to a part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Access {
    Index(usize),
    Member(String),
}

/// A variable or signal, or a part of one: `x`, `x[2]`, `comp.in[0]`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    root: String,
    path: Vec<Access>,
}

fn write_path(out: &mut String, path: &[Access]) {
    for access in path {
        match access {
            Access::Index(i) => out.push_str(&format!("[{i}]")),
            Access::Member(name) => {
                out.push('.');
                out.push_str(name);
            }
        }
    }
}

impl Place {
    fn text(&self) -> String {
        let mut out = self.root.clone();
        write_path(&mut out, &self.path);
        out
    }
}

/// Follow `path` inside a value that holds no component.
fn part_mut<'v>(mut value: &'v mut Value, path: &[Access]) -> Result<&'v mut Value, String> {
    for access in path {
        value = match (value, access) {
            (Value::Array(items), Access::Index(i)) => {
                let len = items.len();
                items
                    .get_mut(*i)
                    .ok_or_else(|| format!("index {i} is outside an array of {len}"))?
            }
            (Value::Bus { bus, fields }, Access::Member(name)) => fields
                .iter_mut()
                .find(|(field, _)| field == name)
                .map(|(_, v)| v)
                .ok_or_else(|| format!("bus `{bus}` has no field `{name}`"))?,
            _ => return Err("the assignment target has another shape".to_string()),
        };
    }
    Ok(value)
}

/// Write `value` over `target`. Signals take a value once and of exactly
/// their shape; a shorter array may overwrite the start of a `var` array.
fn write_value(target: &mut Value, value: Value, is_signal: bool) -> Result<(), String> {
    match (target, value) {
        (_, Value::Unset) => Err("the assigned value uses a signal that has no value yet".into()),
        (Value::Array(items), Value::Array(values)) => {
            if values.len() > items.len() || (is_signal && values.len() != items.len()) {
                return Err(format!(
                    "an array of {} is assigned to an array of {}",
                    values.len(),
                    items.len()
                ));
            }
            for (item, value) in items.iter_mut().zip(values) {
                write_value(item, value, is_signal)?;
            }
            Ok(())
        }
        (Value::Bus { fields, .. }, Value::Bus { fields: values, .. })
            if fields.len() == values.len() =>
        {
            for ((_, item), (_, value)) in fields.iter_mut().zip(values) {
                write_value(item, value, is_signal)?;
            }
            Ok(())
        }
        (Value::Int(_), Value::Int(_)) if is_signal => {
            Err("the signal already has a value".to_string())
        }
        (target @ (Value::Int(_) | Value::Unset), value @ Value::Int(_)) => {
            *target = value;
            Ok(())
        }
        _ => Err("the assigned value has another shape than its target".to_string()),
    }
}

enum Flow {
    Next,
    Return(Value),
}

struct Interpreter<'a> {
    ctx: &'a EvalContext<'a>,
    components: Vec<Component>,
    assigned: Vec<AssignedSignal>,
    /// Signals constrained to {0,1}, per template.
    booleans: HashMap<&'a str, HashSet<String>>,
    iterations: usize,
    call_depth: usize,
}

impl<'a> Interpreter<'a> {
    fn new(ctx: &'a EvalContext<'a>) -> Self {
        Interpreter {
            ctx,
            components: Vec::new(),
            assigned: Vec::new(),
            booleans: ctx
                .templates
                .values()
                .map(|t| (t.name.as_str(), collect_boolean_signals(&t.body)))
                .collect(),
            iterations: 0,
            call_depth: 0,
        }
    }

    // ---- Components ----

    fn run_main(&mut self, template: &Template) -> Result<(), Stop> {
        let mut frame = Frame::new("main", &template.file);
        frame.line = template.line;
        let args = self.ctx.generic_args.clone();
        let id = self.instantiate(
            &frame,
            template,
            args,
            "main".to_string(),
            Some("main".to_string()),
        )?;
        for name in self.components[id].inputs.clone() {
            let Some(value) = self.ctx.input_signals.get(&name) else {
                return Err(frame.error(format!("input signal `{name}` has no value")));
            };
            let target = self.components[id].signals.get_mut(&name);
            write_value(target.expect("declared input"), value.clone(), true)
                .map_err(|e| frame.error(format!("input signal `{name}`: {e}")))?;
            self.note_assigned(Some("main"), &name, value, 0);
        }
        self.run_component(id)
    }

    /// Create a component. The caller runs it once it has all its inputs.
    fn instantiate(
        &mut self,
        frame: &Frame,
        template: &Template,
        args: Vec<Value>,
        name: String,
        path: Option<String>,
    ) -> Result<usize, Stop> {
        if let Some(error) = &template.parse_error {
            return Err(Stop::Error(error.clone()));
        }
        if args.len() != template.generic_params.len() {
            return Err(frame.error(format!(
                "template `{}` takes {} arguments, got {}",
                template.name,
                template.generic_params.len(),
                args.len()
            )));
        }
        let shapes = self.input_shapes(template, &args)?;
        self.components.push(Component {
            template: template.name.clone(),
            name,
            path,
            args,
            inputs: shapes.iter().map(|(name, _)| name.clone()).collect(),
            outputs: Vec::new(),
            missing_inputs: shapes.iter().map(|(_, shape)| leaf_count(shape)).sum(),
            signals: shapes.into_iter().collect(),
            started: false,
            finished: false,
            events: Vec::new(),
        });
        Ok(self.components.len() - 1)
    }

    /// The input signals of a template, found without running it: only the
    /// statements that compute array sizes are executed.
    fn input_shapes(
        &mut self,
        template: &Template,
        args: &[Value],
    ) -> Result<Vec<(String, Value)>, Stop> {
        if let Some(error) = &template.parse_error {
            return Err(Stop::Error(error.clone()));
        }
        let mut frame = Frame::new(&template.name, &template.file);
        for (name, value) in template.generic_params.iter().zip(args) {
            frame.declare(name, value.clone());
        }
        let mut shapes = Vec::new();
        let is_input = |s: &Stmt| {
            matches!(
                s,
                Stmt::InputBusDecl { .. }
                    | Stmt::SignalDecl {
                        kind: SignalKind::Input,
                        ..
                    }
            )
        };
        let end = template
            .body
            .iter()
            .rposition(is_input)
            .map_or(0, |last| last + 1);
        for stmt in &template.body[..end] {
            match stmt {
                Stmt::InputBusDecl {
                    line,
                    name,
                    bus_type,
                } => {
                    frame.line = *line;
                    let Some(bus) = self.ctx.buses.get(bus_type) else {
                        return Err(frame.error(format!("unknown bus `{bus_type}`")));
                    };
                    let fields = bus.fields.iter().map(|f| (f.clone(), Value::Unset));
                    shapes.push((
                        name.clone(),
                        Value::Bus {
                            bus: bus_type.clone(),
                            fields: fields.collect(),
                        },
                    ));
                }
                Stmt::SignalDecl {
                    line,
                    name,
                    kind: SignalKind::Input,
                    dims,
                } => {
                    frame.line = *line;
                    shapes.push((name.clone(), self.shape(&mut frame, dims, Value::Unset)?));
                }
                other => {
                    if !only_variables(other) || self.exec(&mut frame, other).is_err() {
                        // A size that depends on one of these is an error.
                        forget_assigned(other, &mut frame);
                    }
                }
            }
        }
        Ok(shapes)
    }

    fn run_component(&mut self, id: usize) -> Result<(), Stop> {
        let ctx = self.ctx;
        let component = &mut self.components[id];
        component.started = true;
        let template = &ctx.templates[&component.template];
        let mut frame = Frame::new(&template.name, &template.file);
        frame.component = Some(id);
        for (name, value) in template.generic_params.iter().zip(&component.args) {
            frame.declare(name, value.clone());
        }
        for (name, value) in &component.signals {
            frame.declare(name, value.clone());
        }
        let result = self.exec_all(&mut frame, &template.body);
        let component = &mut self.components[id];
        component.events = std::mem::take(&mut frame.events);
        for name in &component.outputs {
            if let Some(value) = frame.get(name) {
                component.signals.insert(name.clone(), value.clone());
            }
        }
        result?;
        // Circom refuses a circuit that leaves an input unassigned.
        for value in frame.scopes.iter().flat_map(HashMap::values) {
            if let Some(name) = self.waiting_component(value) {
                return Err(frame.error(format!("component `{name}` never got all its inputs")));
            }
        }
        self.components[id].finished = true;
        Ok(())
    }

    fn waiting_component(&self, value: &Value) -> Option<String> {
        match value {
            Value::Component(id) if !self.components[*id].started => {
                Some(self.components[*id].name.clone())
            }
            Value::Array(items) => items.iter().find_map(|v| self.waiting_component(v)),
            _ => None,
        }
    }

    fn note_assigned(&mut self, owner: Option<&str>, name: &str, value: &Value, line: u32) {
        if let Some(owner) = owner {
            for (name, value) in value_leaves(&format!("{owner}.{name}"), value) {
                self.assigned.push(AssignedSignal { name, value, line });
            }
        }
    }

    // ---- Statements ----

    fn exec_all(&mut self, frame: &mut Frame, stmts: &[Stmt]) -> Result<Flow, Stop> {
        for stmt in stmts {
            if let Flow::Return(value) = self.exec(frame, stmt)? {
                return Ok(Flow::Return(value));
            }
        }
        Ok(Flow::Next)
    }

    fn exec_block(&mut self, frame: &mut Frame, stmts: &[Stmt]) -> Result<Flow, Stop> {
        frame.scopes.push(HashMap::new());
        let flow = self.exec_all(frame, stmts);
        // After an error the scope stays: the outer frame reads outputs from it.
        if flow.is_ok() {
            frame.scopes.pop();
        }
        flow
    }

    fn count_iteration(&mut self, frame: &Frame) -> Result<(), Stop> {
        self.iterations += 1;
        if self.iterations > MAX_ITERATIONS {
            return Err(frame.error(format!("more than {MAX_ITERATIONS} loop iterations")));
        }
        Ok(())
    }

    fn exec(&mut self, frame: &mut Frame, stmt: &Stmt) -> Result<Flow, Stop> {
        match stmt {
            Stmt::VarDecl {
                line,
                name,
                init,
                dims,
            } => {
                frame.line = *line;
                let init = init.as_ref().map(|e| self.eval(frame, e)).transpose()?;
                let zero = Value::Int(BigUint::ZERO);
                let value = match init {
                    Some(value) if dims.is_empty() => {
                        check_assigned(frame, &value)?;
                        value
                    }
                    init => {
                        let mut value = self.shape(frame, dims, zero)?;
                        if let Some(init) = init {
                            write_value(&mut value, init, false).map_err(|e| frame.error(e))?;
                        }
                        value
                    }
                };
                self.emit_value(frame, name, &value, false);
                frame.declare(name, value);
            }
            Stmt::InputBusDecl { line, .. } => {
                frame.line = *line;
                frame.push_event(EvalEventKind::Step);
            }
            Stmt::SignalDecl {
                line,
                name,
                kind,
                dims,
            } => {
                frame.line = *line;
                if *kind == SignalKind::Input {
                    // A scalar input shows its value here; the elements of an
                    // array input are in the arguments of the call.
                    match frame.get(name).cloned() {
                        Some(value @ Value::Int(_)) => {
                            let is_bool = self.is_boolean(frame, name);
                            self.emit_value(frame, name, &value, is_bool);
                        }
                        _ => frame.push_event(EvalEventKind::Step),
                    }
                } else {
                    let value = self.shape(frame, dims, Value::Unset)?;
                    frame.declare(name, value);
                    if let (SignalKind::Output, Some(id)) = (kind, frame.component) {
                        self.components[id].outputs.push(name.clone());
                    }
                    frame.push_event(EvalEventKind::Step);
                }
            }
            Stmt::Assign { line, op, lhs, rhs } => {
                frame.line = *line;
                self.exec_assign(frame, op, lhs, rhs)?;
            }
            Stmt::Constraint { line, lhs, rhs } => {
                frame.line = *line;
                frame.push_event(EvalEventKind::Step);
                let left = self.eval(frame, lhs)?;
                let right = self.eval(frame, rhs)?;
                check_assigned(frame, &left)?;
                check_assigned(frame, &right)?;
                let left = value_leaves("", &left);
                let right = value_leaves("", &right);
                if left.len() != right.len() {
                    return Err(frame.error("the two sides of `===` have different sizes"));
                }
                for ((_, l), (_, r)) in left.iter().zip(&right) {
                    if l != r {
                        return Err(violation(frame, format!("line {line}: lhs={l} != rhs={r}")));
                    }
                }
            }
            Stmt::If {
                line,
                cond,
                then_block,
                else_block,
            } => {
                frame.line = *line;
                frame.push_event(EvalEventKind::Step);
                let block = if self.is_true(frame, cond)? {
                    then_block
                } else {
                    else_block
                };
                return self.exec_block(frame, block);
            }
            Stmt::While { line, cond, body } => loop {
                frame.line = *line;
                if !self.is_true(frame, cond)? {
                    break;
                }
                self.count_iteration(frame)?;
                frame.push_event(EvalEventKind::Step);
                if let Flow::Return(value) = self.exec_block(frame, body)? {
                    return Ok(Flow::Return(value));
                }
            },
            Stmt::For {
                line,
                init,
                cond,
                update,
                body,
            } => {
                frame.scopes.push(HashMap::new());
                self.exec_silently(frame, init)?;
                loop {
                    frame.line = *line;
                    if !self.is_true(frame, cond)? {
                        break;
                    }
                    self.count_iteration(frame)?;
                    // One event per iteration at the `for` line, so that the
                    // debugger sees the back-edge of the loop.
                    let index = match init.as_ref() {
                        Stmt::VarDecl { name, .. } => frame.get(name).cloned().map(|v| (name, v)),
                        _ => None,
                    };
                    match index {
                        Some((name, value)) => self.emit_value(frame, name, &value, false),
                        None => frame.push_event(EvalEventKind::Step),
                    }
                    if let Flow::Return(value) = self.exec_block(frame, body)? {
                        return Ok(Flow::Return(value));
                    }
                    self.exec_silently(frame, update)?;
                }
                frame.scopes.pop();
            }
            Stmt::ComponentDecl {
                line,
                name,
                template,
                args,
            } => {
                frame.line = *line;
                frame.declare(name, Value::EmptyComponent);
                let place = Place {
                    root: name.clone(),
                    path: Vec::new(),
                };
                self.assign_component(frame, place, template, args)?;
            }
            Stmt::ComponentPlaceholder { line, name } => {
                frame.line = *line;
                frame.declare(name, Value::EmptyComponent);
                frame.push_event(EvalEventKind::Step);
            }
            Stmt::ComponentArrayDecl { line, name, dims } => {
                frame.line = *line;
                let value = self.shape(frame, dims, Value::EmptyComponent)?;
                frame.declare(name, value);
                frame.push_event(EvalEventKind::Step);
            }
            Stmt::ExprStmt { line, expr } => {
                frame.line = *line;
                frame.push_event(EvalEventKind::Step);
                match expr {
                    Expr::Call(name, args) if name == "assert" && args.len() == 1 => {
                        if !self.is_true(frame, &args[0])? {
                            return Err(violation(
                                frame,
                                format!("line {line}: the assertion does not hold"),
                            ));
                        }
                    }
                    other => {
                        self.eval(frame, other)?;
                    }
                }
            }
            Stmt::Return { line, value } => {
                frame.line = *line;
                let Some(value) = value else {
                    return Err(frame.error("`return` without a value"));
                };
                let value = self.eval(frame, value)?;
                check_assigned(frame, &value)?;
                return Ok(Flow::Return(value));
            }
        }
        Ok(Flow::Next)
    }

    /// Execute a statement whose events are not shown, unless it fails.
    fn exec_silently(&mut self, frame: &mut Frame, stmt: &Stmt) -> Result<(), Stop> {
        let shown = frame.events.len();
        let result = self.exec(frame, stmt);
        if result.is_ok() {
            frame.events.truncate(shown);
        }
        result.map(|_| ())
    }

    fn exec_assign(
        &mut self,
        frame: &mut Frame,
        op: &AssignOp,
        lhs: &Expr,
        rhs: &Expr,
    ) -> Result<(), Stop> {
        if let (AssignOp::VarAssign, Expr::Call(name, args)) = (op, strip_parens(rhs)) {
            if self.ctx.templates.contains_key(name) {
                let place = self.place(frame, lhs)?;
                return self.assign_component(frame, place, name, args);
            }
        }
        let value = self.eval(frame, rhs)?;
        let mut targets = Vec::new();
        match (lhs, value) {
            (Expr::Tuple(items), Value::Tuple(values)) if items.len() == values.len() => {
                targets.extend(items.iter().zip(values));
            }
            (Expr::Tuple(_), _) | (_, Value::Tuple(_)) => {
                return Err(frame.error("the two sides of the assignment have different sizes"));
            }
            (lhs, value) => targets.push((lhs, value)),
        }
        let from_boolean = self.reads_boolean_output(frame, rhs);
        for (target, value) in targets {
            if matches!(target, Expr::Ident(name) if name == "_") {
                continue;
            }
            let place = self.place(frame, target)?;
            self.store(frame, op, &place, value, from_boolean)?;
        }
        if matches!(strip_parens(rhs), Expr::Anonymous { .. }) {
            // Marks where the anonymous component ran. Its own steps are not
            // shown; the `anonymous_components` event names it.
            frame.push_event(EvalEventKind::Step);
        }
        Ok(())
    }

    /// Assign `value` to a variable or signal and show it; run the component
    /// that got its last input by it.
    fn store(
        &mut self,
        frame: &mut Frame,
        op: &AssignOp,
        place: &Place,
        value: Value,
        from_boolean: bool,
    ) -> Result<(), Stop> {
        let is_signal = *op != AssignOp::VarAssign;
        check_assigned(frame, &value)?;
        let fail = |frame: &Frame, e: String| frame.error(format!("`{}`: {e}", place.text()));

        let Some((id, rest)) = self.component_in_place(frame, place)? else {
            let Some(root) = frame.get_mut(&place.root) else {
                return Err(frame.error(format!("`{}` is not declared", place.root)));
            };
            let written =
                part_mut(root, &place.path).and_then(|t| write_value(t, value.clone(), is_signal));
            written.map_err(|e| fail(frame, e))?;
            if is_signal {
                let owner = frame
                    .component
                    .and_then(|id| self.components[id].path.clone());
                self.note_assigned(owner.as_deref(), &place.text(), &value, frame.line);
            }
            let is_bool = is_signal
                && (from_boolean || (place.path.is_empty() && self.is_boolean(frame, &place.root)));
            self.emit_value(frame, &place.text(), &value, is_bool);
            return Ok(());
        };

        let Some((Access::Member(signal), inner)) = rest.split_first() else {
            return Err(fail(frame, "a component cannot take a value".to_string()));
        };
        if self.components[id].started {
            return Err(fail(frame, "the component has already run".to_string()));
        }
        let Some(target) = self.components[id].signals.get_mut(signal) else {
            return Err(fail(
                frame,
                "the component has no such input signal".to_string(),
            ));
        };
        part_mut(target, inner)
            .and_then(|t| write_value(t, value.clone(), true))
            .map_err(|e| fail(frame, e))?;
        let mut name = signal.clone();
        write_path(&mut name, inner);
        let owner = self.components[id].path.clone();
        self.note_assigned(owner.as_deref(), &name, &value, frame.line);

        let template = &self.components[id].template;
        let is_bool = from_boolean
            || (inner.is_empty()
                && self
                    .booleans
                    .get(template.as_str())
                    .is_some_and(|b| b.contains(signal)));
        self.emit_value(frame, &place.text(), &value, is_bool);

        let component = &mut self.components[id];
        component.missing_inputs -= leaf_count(&value);
        if component.missing_inputs == 0 {
            self.run_component(id)?;
        }
        Ok(())
    }

    /// `place = Template(args);`
    fn assign_component(
        &mut self,
        frame: &mut Frame,
        place: Place,
        template: &str,
        args: &[Expr],
    ) -> Result<(), Stop> {
        let ctx = self.ctx;
        let Some(definition) = ctx.templates.get(template) else {
            return Err(frame.error(format!("unknown template `{template}`")));
        };
        let args = args
            .iter()
            .map(|e| self.eval(frame, e))
            .collect::<Result<Vec<_>, _>>()?;
        let name = place.text();
        let path = frame
            .component
            .and_then(|id| self.components[id].path.as_ref())
            .map(|parent| format!("{parent}.{name}"));
        let id = self.instantiate(frame, definition, args, name, path)?;
        let slot = frame
            .get_mut(&place.root)
            .ok_or_else(|| "it is not declared".to_string())
            .and_then(|root| part_mut(root, &place.path))
            .and_then(|slot| match slot {
                Value::EmptyComponent => Ok(slot),
                _ => Err("it is not a component without a template".to_string()),
            });
        match slot {
            Ok(slot) => *slot = Value::Component(id),
            Err(e) => return Err(frame.error(format!("`{}`: {e}", place.text()))),
        }
        frame.push_event(EvalEventKind::ComponentEnter { component: id });
        if self.components[id].missing_inputs == 0 {
            self.run_component(id)?;
        }
        Ok(())
    }

    fn emit_value(&self, frame: &mut Frame, name: &str, value: &Value, is_bool: bool) {
        for (name, value) in value_leaves(name, value) {
            let is_bool = is_bool && value <= BigUint::from(1u8);
            frame.push_event(EvalEventKind::Variable {
                name,
                value,
                is_bool,
            });
        }
    }

    /// Whether the running template constrains its signal `name` to {0,1}.
    fn is_boolean(&self, frame: &Frame, name: &str) -> bool {
        self.booleans
            .get(frame.name.as_str())
            .is_some_and(|b| b.contains(name))
    }

    /// Whether `e` only reads a component's signal that is constrained to
    /// {0,1}, as in `out <== isz.out;`.
    fn reads_boolean_output(&mut self, frame: &mut Frame, e: &Expr) -> bool {
        let Expr::Member(component, signal) = strip_parens(e) else {
            return false;
        };
        let Ok(place) = self.place(frame, component) else {
            return false;
        };
        let Ok(Value::Component(id)) = self.lookup(frame, &place) else {
            return false;
        };
        self.booleans
            .get(self.components[*id].template.as_str())
            .is_some_and(|b| b.contains(signal))
    }

    // ---- Places ----

    fn place(&mut self, frame: &mut Frame, e: &Expr) -> Result<Place, Stop> {
        match e {
            Expr::Ident(name) => Ok(Place {
                root: name.clone(),
                path: Vec::new(),
            }),
            Expr::Member(base, name) => {
                let mut place = self.place(frame, base)?;
                place.path.push(Access::Member(name.clone()));
                Ok(place)
            }
            Expr::Index(base, index) => {
                let mut place = self.place(frame, base)?;
                let index = self.index(frame, index)?;
                place.path.push(Access::Index(index));
                Ok(place)
            }
            Expr::Paren(inner) => self.place(frame, inner),
            _ => Err(frame.error("this expression names no variable or signal")),
        }
    }

    /// If `place` goes through a component: that component, and the path
    /// inside it.
    fn component_in_place(
        &self,
        frame: &Frame,
        place: &Place,
    ) -> Result<Option<(usize, Vec<Access>)>, Stop> {
        for end in 0..=place.path.len() {
            let prefix = Place {
                root: place.root.clone(),
                path: place.path[..end].to_vec(),
            };
            if let Value::Component(id) = self.lookup(frame, &prefix)? {
                return Ok(Some((*id, place.path[end..].to_vec())));
            }
        }
        Ok(None)
    }

    fn lookup<'v>(&'v self, frame: &'v Frame, place: &Place) -> Result<&'v Value, Stop> {
        let fail = |e: String| frame.error(format!("`{}`: {e}", place.text()));
        let mut value = frame
            .get(&place.root)
            .ok_or_else(|| frame.error(format!("`{}` is not declared", place.root)))?;
        for access in &place.path {
            value = match (value, access) {
                (Value::Array(items), Access::Index(i)) => items.get(*i).ok_or_else(|| {
                    fail(format!("index {i} is outside an array of {}", items.len()))
                })?,
                (Value::Component(id), Access::Member(name)) => self.components[*id]
                    .signals
                    .get(name)
                    .ok_or_else(|| fail(format!("signal `{name}` has no value yet")))?,
                (Value::Bus { fields, .. }, Access::Member(name)) => fields
                    .iter()
                    .find(|(field, _)| field == name)
                    .map(|(_, v)| v)
                    .ok_or_else(|| fail(format!("no field `{name}`")))?,
                _ => return Err(fail("it has another shape".to_string())),
            };
        }
        Ok(value)
    }

    // ---- Expressions ----

    /// An array with these dimensions and `leaf` in every place.
    fn shape(&mut self, frame: &mut Frame, dims: &[Expr], leaf: Value) -> Result<Value, Stop> {
        let mut value = leaf;
        let mut scalars = 1usize;
        for dim in dims.iter().rev() {
            let len = self.index(frame, dim)?;
            scalars = scalars.saturating_mul(len);
            if scalars > MAX_ARRAY_SCALARS {
                return Err(frame.error("the array is too large"));
            }
            value = Value::Array(vec![value; len]);
        }
        Ok(value)
    }

    fn index(&mut self, frame: &mut Frame, e: &Expr) -> Result<usize, Stop> {
        let value = self.int(frame, e)?;
        usize::try_from(&value)
            .map_err(|_| frame.error(format!("{value} is no array index or array size")))
    }

    fn is_true(&mut self, frame: &mut Frame, e: &Expr) -> Result<bool, Stop> {
        Ok(Field::is_true(&self.int(frame, e)?))
    }

    fn int(&mut self, frame: &mut Frame, e: &Expr) -> Result<BigUint, Stop> {
        match self.eval(frame, e)? {
            Value::Int(n) => Ok(n),
            value => {
                check_assigned(frame, &value)?;
                Err(frame.error("a number is needed here"))
            }
        }
    }

    fn eval(&mut self, frame: &mut Frame, e: &Expr) -> Result<Value, Stop> {
        let field = self.ctx.field;
        let value = match e {
            Expr::Int(n) => Value::Int(field.reduce(n.clone())),
            Expr::Ident(_) | Expr::Member(..) | Expr::Index(..) => {
                let place = self.place(frame, e)?;
                self.lookup(frame, &place)?.clone()
            }
            Expr::Paren(inner) => self.eval(frame, inner)?,
            Expr::Array(items) => Value::Array(self.eval_all(frame, items)?),
            Expr::Tuple(items) => Value::Tuple(self.eval_all(frame, items)?),
            Expr::Ternary(cond, yes, no) => {
                let branch = if self.is_true(frame, cond)? { yes } else { no };
                self.eval(frame, branch)?
            }
            Expr::Unary(op, inner) => {
                let v = self.int(frame, inner)?;
                Value::Int(match op {
                    UnaryOp::Neg => field.neg(&v),
                    UnaryOp::Not => field.not(&v),
                })
            }
            Expr::Binary(op, l, r) => {
                let a = self.int(frame, l)?;
                let b = self.int(frame, r)?;
                Value::Int(self.binary(frame, *op, &a, &b)?)
            }
            Expr::Call(name, args) => {
                let args = self.eval_all(frame, args)?;
                self.call(frame, name, args)?
            }
            Expr::Anonymous {
                template,
                args,
                inputs,
            } => self.run_anonymous(frame, template, args, inputs)?,
        };
        Ok(value)
    }

    fn eval_all(&mut self, frame: &mut Frame, items: &[Expr]) -> Result<Vec<Value>, Stop> {
        items.iter().map(|e| self.eval(frame, e)).collect()
    }

    fn binary(&self, frame: &Frame, op: BinOp, a: &BigUint, b: &BigUint) -> Result<BigUint, Stop> {
        let field = self.ctx.field;
        let by_zero = || frame.error("division by zero");
        let ordering = || field.compare(a, b);
        Ok(match op {
            BinOp::Add => field.add(a, b),
            BinOp::Sub => field.sub(a, b),
            BinOp::Mul => field.mul(a, b),
            BinOp::Div => field.div(a, b),
            BinOp::IntDiv => field.int_div(a, b).ok_or_else(by_zero)?,
            BinOp::Mod => field.modulo(a, b).ok_or_else(by_zero)?,
            BinOp::Pow => field.pow(a, b),
            BinOp::Lt => Field::truth(ordering().is_lt()),
            BinOp::Le => Field::truth(ordering().is_le()),
            BinOp::Gt => Field::truth(ordering().is_gt()),
            BinOp::Ge => Field::truth(ordering().is_ge()),
            BinOp::Eq => Field::truth(a == b),
            BinOp::Ne => Field::truth(a != b),
            BinOp::And => Field::truth(Field::is_true(a) && Field::is_true(b)),
            BinOp::Or => Field::truth(Field::is_true(a) || Field::is_true(b)),
            BinOp::BitAnd => field.bit_and(a, b),
            BinOp::BitOr => field.bit_or(a, b),
            BinOp::BitXor => field.bit_xor(a, b),
            BinOp::Shl => field.shl(a, b),
            BinOp::Shr => field.shr(a, b),
        })
    }

    /// Call a `function`. Functions see only their parameters and record no
    /// events.
    fn call(&mut self, caller: &mut Frame, name: &str, args: Vec<Value>) -> Result<Value, Stop> {
        let ctx = self.ctx;
        let Some(function) = ctx.functions.get(name) else {
            return Err(caller.error(format!("unknown function `{name}`")));
        };
        if let Some(error) = &function.parse_error {
            return Err(Stop::Error(error.clone()));
        }
        if args.len() != function.params.len() {
            return Err(caller.error(format!(
                "function `{name}` takes {} arguments, got {}",
                function.params.len(),
                args.len()
            )));
        }
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(caller.error(format!("more than {MAX_CALL_DEPTH} nested calls")));
        }
        let mut frame = Frame::new(name, &function.file);
        frame.line = function.line;
        for (param, value) in function.params.iter().zip(args) {
            check_assigned(caller, &value)?;
            frame.declare(param, value);
        }
        self.call_depth += 1;
        let flow = self.exec_all(&mut frame, &function.body);
        self.call_depth -= 1;
        let flow = flow.inspect_err(|stop| show_inner_violation(caller, stop))?;
        match flow {
            Flow::Return(value) => Ok(value),
            Flow::Next => Err(frame.error(format!("function `{name}` ends without `return`"))),
        }
    }

    /// `Template(args)(inputs)`: create the component, give it its inputs, and
    /// return its outputs.
    fn run_anonymous(
        &mut self,
        frame: &mut Frame,
        template: &str,
        args: &[Expr],
        inputs: &[(Option<String>, Expr)],
    ) -> Result<Value, Stop> {
        let ctx = self.ctx;
        let Some(definition) = ctx.templates.get(template) else {
            return Err(frame.error(format!("unknown template `{template}`")));
        };
        let args = self.eval_all(frame, args)?;
        let id = self.instantiate(frame, definition, args, template.to_string(), None)?;
        let names = self.components[id].inputs.clone();
        if names.len() != inputs.len() {
            return Err(frame.error(format!(
                "`{template}` has {} inputs, got {}",
                names.len(),
                inputs.len()
            )));
        }
        for (position, (name, e)) in inputs.iter().enumerate() {
            let name = name.as_ref().unwrap_or(&names[position]);
            let value = self.eval(frame, e)?;
            check_assigned(frame, &value)?;
            let Some(target) = self.components[id].signals.get_mut(name) else {
                return Err(frame.error(format!("`{template}` has no input `{name}`")));
            };
            write_value(target, value, true)
                .map_err(|e| frame.error(format!("input `{name}` of `{template}`: {e}")))?;
        }
        self.components[id].missing_inputs = 0;
        if let Err(stop) = self.run_component(id) {
            show_inner_violation(frame, &stop);
            return Err(stop);
        }
        let component = &self.components[id];
        let mut outputs: Vec<Value> = component
            .outputs
            .iter()
            .map(|name| component.signals[name].clone())
            .collect();
        Ok(if outputs.len() == 1 {
            outputs.remove(0)
        } else {
            Value::Tuple(outputs)
        })
    }
}

/// The steps inside functions and anonymous components are not shown. When an
/// assertion fails there, record it at the statement that ran them.
fn show_inner_violation(frame: &mut Frame, stop: &Stop) {
    let Stop::Violation(v) = stop else {
        return;
    };
    let line = frame.line;
    let has_step = frame.events.last().is_some_and(|e| {
        let is_step = matches!(e.kind, EvalEventKind::Step);
        is_step && e.line == line
    });
    if !has_step {
        frame.push_event(EvalEventKind::Step);
    }
    let text = v.text.clone();
    frame.push_event(EvalEventKind::ConstraintViolation { text });
}

/// Record a constraint or assertion that does not hold, and stop.
fn violation(frame: &mut Frame, text: String) -> Stop {
    let text = match frame.component {
        Some(_) => text,
        None => format!("function {}, {text}", frame.name),
    };
    frame.push_event(EvalEventKind::ConstraintViolation { text: text.clone() });
    Stop::Violation(Violation {
        template: frame.name.clone(),
        line: frame.line,
        text,
    })
}

/// Whether a statement only computes `var`s.
fn only_variables(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::VarDecl { .. } => true,
        Stmt::Assign { op, .. } => *op == AssignOp::VarAssign,
        Stmt::If {
            then_block,
            else_block,
            ..
        } => then_block.iter().chain(else_block).all(only_variables),
        Stmt::While { body, .. } | Stmt::For { body, .. } => body.iter().all(only_variables),
        _ => false,
    }
}

/// Remove every variable that `stmt` assigns, at any depth.
fn forget_assigned(stmt: &Stmt, frame: &mut Frame) {
    match stmt {
        Stmt::VarDecl { name, .. } => frame.scopes.iter_mut().for_each(|s| {
            s.remove(name);
        }),
        Stmt::Assign { lhs, .. } => {
            let mut root = lhs;
            while let Expr::Index(base, _) | Expr::Member(base, _) | Expr::Paren(base) = root {
                root = base;
            }
            if let Expr::Ident(name) = root {
                frame.scopes.iter_mut().for_each(|s| {
                    s.remove(name);
                });
            }
        }
        Stmt::If {
            then_block,
            else_block,
            ..
        } => then_block
            .iter()
            .chain(else_block)
            .for_each(|s| forget_assigned(s, frame)),
        Stmt::While { body, .. } => body.iter().for_each(|s| forget_assigned(s, frame)),
        Stmt::For {
            init, update, body, ..
        } => {
            forget_assigned(init, frame);
            forget_assigned(update, frame);
            body.iter().for_each(|s| forget_assigned(s, frame));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_template() {
        let src = "template Foo() {\n  signal output x;\n  x <== 42;\n}\n";
        let templates = parse_templates(src);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "Foo");
        assert_eq!(templates[0].body.len(), 2);
    }

    #[test]
    fn evaluate_constants() {
        let src = "template Foo() {\n  signal output x;\n  x <== 6 + 7;\n}\n";
        let templates = parse_templates(src);
        let mut tmap = HashMap::new();
        for t in &templates {
            tmap.insert(t.name.clone(), t.clone());
        }
        let empty_fns = HashMap::new();
        let empty_buses = HashMap::new();
        let ctx = EvalContext {
            templates: &tmap,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &empty_fns,
            buses: &empty_buses,
            field: &Field::default(),
        };
        let result = evaluate_template(&templates[0], &ctx);
        assert_eq!(result.outputs.get("x"), Some(&BigUint::from(13u32)));
    }

    #[test]
    fn evaluate_for_loop() {
        let src = "template Foo() {\n  signal output total;\n  var acc = 0;\n  for (var i = 0; i < 5; i++) {\n    acc = acc + i * 2;\n  }\n  total <== acc;\n}\n";
        let templates = parse_templates(src);
        let mut tmap = HashMap::new();
        for t in &templates {
            tmap.insert(t.name.clone(), t.clone());
        }
        let empty_fns = HashMap::new();
        let empty_buses = HashMap::new();
        let ctx = EvalContext {
            templates: &tmap,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &empty_fns,
            buses: &empty_buses,
            field: &Field::default(),
        };
        let result = evaluate_template(&templates[0], &ctx);
        assert_eq!(result.outputs.get("total"), Some(&BigUint::from(20u32)));
    }

    #[test]
    fn evaluate_if() {
        let src = "template Foo() {\n  signal output b;\n  var s = 7;\n  var x;\n  if (s > 5) {\n    x = 100;\n  } else {\n    x = 1;\n  }\n  b <== x;\n}\n";
        let templates = parse_templates(src);
        let mut tmap = HashMap::new();
        for t in &templates {
            tmap.insert(t.name.clone(), t.clone());
        }
        let empty_fns = HashMap::new();
        let empty_buses = HashMap::new();
        let ctx = EvalContext {
            templates: &tmap,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &empty_fns,
            buses: &empty_buses,
            field: &Field::default(),
        };
        let result = evaluate_template(&templates[0], &ctx);
        assert_eq!(result.outputs.get("b"), Some(&BigUint::from(100u32)));
    }

    #[test]
    fn evaluate_interleaved_component_chain_via_intermediate_signal() {
        let src = r#"
template Double() {
  signal input x;
  signal output y;
  y <== x * 2;
}
template AddTen() {
  signal input v;
  signal output out;
  out <== v + 10;
}
template Main() {
  signal output final_out;
  component d = Double();
  component a = AddTen();
  d.x <== 7;
  signal mid;
  mid <== d.y + 1;
  a.v <== mid;
  final_out <== a.out;
}
"#;
        let templates = parse_templates(src);
        let mut tmap = HashMap::new();
        for t in &templates {
            tmap.insert(t.name.clone(), t.clone());
        }
        let empty_fns = HashMap::new();
        let empty_buses = HashMap::new();
        let ctx = EvalContext {
            templates: &tmap,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &empty_fns,
            buses: &empty_buses,
            field: &Field::default(),
        };
        let main_tpl = tmap.get("Main").expect("Main template");
        let result = evaluate_template(main_tpl, &ctx);
        // d.y = 14, mid = 15, a.out = 25 — without source-order pre-pass
        // interleaving, `mid` would be 0 when `a` is pre-evaluated.
        assert_eq!(result.outputs.get("final_out"), Some(&BigUint::from(25u32)));
    }

    #[test]
    fn evaluate_for_loop_emits_per_iteration_index_and_var_updates() {
        let src = "template Loop() {\n  signal output total;\n  var acc = 0;\n  for (var i = 0; i < 3; i++) {\n    acc = acc + i;\n  }\n  total <== acc;\n}\n";
        let templates = parse_templates(src);
        let mut tmap = HashMap::new();
        for t in &templates {
            tmap.insert(t.name.clone(), t.clone());
        }
        let empty_fns = HashMap::new();
        let empty_buses = HashMap::new();
        let ctx = EvalContext {
            templates: &tmap,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &empty_fns,
            buses: &empty_buses,
            field: &Field::default(),
        };
        let result = evaluate_template(&templates[0], &ctx);
        let vars: Vec<(String, BigUint)> = result
            .events
            .iter()
            .filter_map(|ev| match &ev.kind {
                EvalEventKind::Variable { name, value, .. } => Some((name.clone(), value.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            vars,
            vec![
                ("acc".to_string(), BigUint::from(0u32)),
                ("i".to_string(), BigUint::from(0u32)),
                ("acc".to_string(), BigUint::from(0u32)),
                ("i".to_string(), BigUint::from(1u32)),
                ("acc".to_string(), BigUint::from(1u32)),
                ("i".to_string(), BigUint::from(2u32)),
                ("acc".to_string(), BigUint::from(3u32)),
                ("total".to_string(), BigUint::from(3u32)),
            ]
        );
    }

    #[test]
    fn evaluate_constraint_violation_message_is_concise() {
        let src = "template Bad() {\n  signal output x;\n  x <== 5;\n  x === 9;\n}\n";
        let templates = parse_templates(src);
        let mut tmap = HashMap::new();
        for t in &templates {
            tmap.insert(t.name.clone(), t.clone());
        }
        let empty_fns = HashMap::new();
        let empty_buses = HashMap::new();
        let ctx = EvalContext {
            templates: &tmap,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &empty_fns,
            buses: &empty_buses,
            field: &Field::default(),
        };
        let result = evaluate_template(&templates[0], &ctx);
        let viols: Vec<&str> = result
            .events
            .iter()
            .filter_map(|ev| match &ev.kind {
                EvalEventKind::ConstraintViolation { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(viols, vec!["line 4: lhs=5 != rhs=9"]);
    }
}
