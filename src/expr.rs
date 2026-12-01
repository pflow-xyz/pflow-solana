//! The guard expression tree this backend translates and evaluates.
//!
//! Parsing is not done here: guards are parsed by `pflow_tokenmodel::guard`
//! (the Rust port of go-pflow's `tokenmodel/guard`, shared with
//! pflow-solidity) and its AST is lowered into this small tree by
//! [`lower`]. Keeping a local tree means the two things this crate does
//! with a guard, emit a `require!` and evaluate it in the reference
//! machine, walk one shape and cannot drift apart, and that a construct
//! with no exact on-chain meaning is refused in exactly one place.

use std::fmt;

use pflow_tokenmodel::guard::{self as g, Node};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Or => "||",
            BinOp::And => "&&",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
        }
    }

    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
    }

    pub fn is_arith(self) -> bool {
        matches!(
            self,
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
        )
    }

    fn from_str(op: &str) -> Result<BinOp, String> {
        Ok(match op {
            "||" => BinOp::Or,
            "&&" => BinOp::And,
            "==" => BinOp::Eq,
            "!=" => BinOp::Ne,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            "*" => BinOp::Mul,
            // Integer division, truncating, as CEL's int64 (and
            // `pflow_tokenmodel::firing`) divides; by zero is an error.
            "/" => BinOp::Div,
            "%" => BinOp::Rem,
            other => return Err(format!("operator {other} is not supported")),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    /// `obj[index]`
    Index(Box<Expr>, Box<Expr>),
    /// `obj.field`
    Field(Box<Expr>, String),
    Call(String, Vec<Expr>),
    Ident(String),
    Int(i128),
    Bool(bool),
    Str(String),
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::Bin(op, l, r) => write!(f, "({l} {} {r})", op.symbol()),
            Expr::Not(e) => write!(f, "!{e}"),
            Expr::Index(o, i) => write!(f, "{o}[{i}]"),
            Expr::Field(o, n) => write!(f, "{o}.{n}"),
            Expr::Call(n, args) => {
                write!(f, "{n}(")?;
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{a}")?;
                }
                write!(f, ")")
            }
            Expr::Ident(n) => write!(f, "{n}"),
            Expr::Int(n) => write!(f, "{n}"),
            Expr::Bool(b) => write!(f, "{b}"),
            Expr::Str(s) => write!(f, "{s:?}"),
        }
    }
}

impl Expr {
    /// Splits top-level `&&` into clauses: one `require!` each, so a
    /// rejection names the clause that failed (as pflow-solidity does).
    pub fn clauses(&self) -> Vec<&Expr> {
        match self {
            Expr::Bin(BinOp::And, l, r) => {
                let mut v = l.clauses();
                v.extend(r.clauses());
                v
            }
            e => vec![e],
        }
    }

    /// For `a[b][c]`, the root identifier and the key expressions in order.
    pub fn index_chain(&self) -> Option<(&str, Vec<&Expr>)> {
        match self {
            Expr::Index(obj, idx) => {
                let (root, mut keys) = match obj.as_ref() {
                    Expr::Ident(n) => (n.as_str(), Vec::new()),
                    inner @ Expr::Index(..) => inner.index_chain()?,
                    _ => return None,
                };
                keys.push(idx.as_ref());
                Some((root, keys))
            }
            _ => None,
        }
    }
}

/// Parses a guard with the shared tokenmodel parser and lowers it.
pub fn parse(src: &str) -> Result<Expr, String> {
    let node = g::parse(src).map_err(|e| format!("guard {src:?}: {e}"))?;
    lower(&node).map_err(|e| format!("guard {src:?}: {e}"))
}

/// Lowers the shared guard AST into [`Expr`], refusing what a program
/// would compute differently from the evaluator (fractions, division).
pub fn lower(node: &Node) -> Result<Expr, String> {
    Ok(match node {
        Node::Binary { op, left, right } => Expr::Bin(
            BinOp::from_str(op)?,
            Box::new(lower(left)?),
            Box::new(lower(right)?),
        ),
        Node::Unary { op, operand } => match op.as_str() {
            "!" => Expr::Not(Box::new(lower(operand)?)),
            "-" => Expr::Bin(
                BinOp::Sub,
                Box::new(Expr::Int(0)),
                Box::new(lower(operand)?),
            ),
            other => return Err(format!("unary operator {other} is not supported")),
        },
        Node::Index { object, index } => {
            Expr::Index(Box::new(lower(object)?), Box::new(lower(index)?))
        }
        Node::Field { object, field } => Expr::Field(Box::new(lower(object)?), field.clone()),
        Node::Call { func, args } => Expr::Call(
            func.clone(),
            args.iter().map(lower).collect::<Result<_, _>>()?,
        ),
        Node::Identifier(name) => Expr::Ident(name.clone()),
        Node::Number(value) => Expr::Int(*value as i128),
        Node::Float(value) => {
            return Err(format!(
                "fractional literal {value} has no integer equivalent on chain"
            ))
        }
        Node::Str(value) => Expr::Str(value.clone()),
        Node::Bool(value) => Expr::Bool(*value),
    })
}
