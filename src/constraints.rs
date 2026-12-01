//! The net's own invariants, checked on the reference machine.
//!
//! A schema's constraints (`sum(balances) == totalSupply`,
//! `forall t: sum(balances[t]) == tokenSupply[t]`) are not translated on
//! chain, by either backend. They are checked here instead, after every
//! accepted step of the trace: a constraint the net breaks is a bug in the
//! net, and the generated program reproduces it faithfully, so it is
//! reported next to the parity results rather than hidden by them.
//!
//! Supported: an optional `forall v:` prefix (v ranges over every key in
//! the test pool), one top-level `=>`, `sum(map)` and `sum(map[k])` over
//! partially indexed maps, comparisons, `&&`, `||`, `!`, `+`, `-`, `*`,
//! `address(0)`. Anything else is reported as not checked.

use pflow_tokenmodel::guard::{self, Node};

use crate::harness::{Machine, ADDRESSES, IDS, V};
use crate::types::StateTy;

#[derive(Debug, Clone)]
enum CV {
    U(i128),
    A(String),
    B(bool),
    /// A pool key bound by `forall`: compares as an address or an integer.
    Key(String),
    /// A (partially indexed) map: remaining keys -> value.
    Map(Vec<(Vec<String>, V)>, V),
}

impl CV {
    fn key(&self) -> Option<String> {
        match self {
            CV::U(n) => Some(n.to_string()),
            CV::A(a) | CV::Key(a) => Some(a.clone()),
            CV::B(b) => Some(b.to_string()),
            CV::Map(..) => None,
        }
    }
    fn int(&self) -> Option<i128> {
        match self {
            CV::U(n) => Some(*n),
            CV::Key(k) => k.parse().ok(),
            _ => None,
        }
    }
}

fn from_v(v: V) -> CV {
    match v {
        V::U(n) => CV::U(n),
        V::A(a) => CV::A(a),
        V::B(b) => CV::B(b),
    }
}

/// A parsed constraint, ready to evaluate repeatedly.
pub struct Constraint {
    pub id: String,
    pub expr: String,
    var: Option<String>,
    premise: Option<Node>,
    body: Node,
}

impl Constraint {
    pub fn parse(id: &str, expr: &str) -> Result<Constraint, String> {
        let mut rest = expr.trim();
        let mut var = None;
        if let Some(r) = rest.strip_prefix("forall ") {
            let (v, body) = r
                .split_once(':')
                .ok_or_else(|| "forall without ':'".to_string())?;
            var = Some(v.trim().to_string());
            rest = body.trim();
        }
        let (premise, body) = match rest.split_once("=>") {
            Some((p, b)) => (Some(p.trim()), b.trim()),
            None => (None, rest),
        };
        let parse = |s: &str| guard::parse(s).map_err(|e| e.to_string());
        Ok(Constraint {
            id: id.into(),
            expr: expr.into(),
            var,
            premise: premise.map(parse).transpose()?,
            body: parse(body)?,
        })
    }

    /// Whether the constraint holds in the machine's current state.
    pub fn holds(&self, m: &Machine) -> Result<bool, String> {
        let domain: Vec<String> = match &self.var {
            None => vec![String::new()],
            Some(_) => ADDRESSES
                .iter()
                .map(|s| s.to_string())
                .chain(std::iter::once("zero".to_string()))
                .chain(IDS.iter().map(|i| i.to_string()))
                .collect(),
        };
        for k in domain {
            let bound = self.var.as_ref().map(|v| (v.as_str(), k.as_str()));
            if let Some(p) = &self.premise {
                if !truth(eval(m, p, bound)?)? {
                    continue;
                }
            }
            if !truth(eval(m, &self.body, bound)?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn truth(v: CV) -> Result<bool, String> {
    match v {
        CV::B(b) => Ok(b),
        other => Err(format!("not a boolean: {other:?}")),
    }
}

fn state_value(m: &Machine, name: &str) -> Option<CV> {
    let si = m.plan.state(name)?;
    Some(match &m.plan.states[si].ty {
        StateTy::Token | StateTy::Scalar(_) => from_v(m.world.marking[&si].clone()),
        StateTy::Map { value, .. } => CV::Map(
            m.world
                .entries
                .iter()
                .filter(|((s, _), _)| *s == si)
                .map(|((_, k), v)| (k.clone(), v.clone()))
                .collect(),
            V::zero(*value),
        ),
    })
}

fn eval(m: &Machine, n: &Node, bound: Option<(&str, &str)>) -> Result<CV, String> {
    Ok(match n {
        Node::Identifier(name) => {
            if let Some((v, k)) = bound {
                if name == v {
                    return Ok(CV::Key(k.into()));
                }
            }
            state_value(m, name).ok_or_else(|| format!("unknown name {name}"))?
        }
        Node::Number(n) => CV::U(*n as i128),
        Node::Bool(b) => CV::B(*b),
        Node::Str(s) => state_value(m, s).ok_or_else(|| format!("unknown state {s:?}"))?,
        Node::Call { func, args } => match (func.as_str(), args.as_slice()) {
            ("address", [Node::Number(0)]) => CV::A("zero".into()),
            ("sum", [arg]) => match eval(m, arg, bound)? {
                CV::Map(entries, _) => CV::U(
                    entries
                        .iter()
                        .map(|(_, v)| match v {
                            V::U(n) => *n,
                            _ => 0,
                        })
                        .sum(),
                ),
                other => return Err(format!("sum of {other:?}")),
            },
            _ => return Err(format!("call {func} is not supported")),
        },
        Node::Index { object, index } => {
            let obj = eval(m, object, bound)?;
            let key = eval(m, index, bound)?.key().ok_or("a map is not a key")?;
            match obj {
                CV::Map(entries, zero) => {
                    let rest: Vec<(Vec<String>, V)> = entries
                        .into_iter()
                        .filter(|(k, _)| k.first() == Some(&key))
                        .map(|(k, v)| (k[1..].to_vec(), v))
                        .collect();
                    match rest.first() {
                        Some((k, v)) if k.is_empty() => from_v(v.clone()),
                        None if is_leaf(m, object) => from_v(zero),
                        _ => CV::Map(rest, zero),
                    }
                }
                other => return Err(format!("indexing {other:?}")),
            }
        }
        Node::Unary { op, operand } if op == "!" => CV::B(!truth(eval(m, operand, bound)?)?),
        Node::Binary { op, left, right } => {
            if op == "&&" || op == "||" {
                let l = truth(eval(m, left, bound)?)?;
                if (op == "&&") != l {
                    return Ok(CV::B(l));
                }
                return Ok(CV::B(truth(eval(m, right, bound)?)?));
            }
            let l = eval(m, left, bound)?;
            let r = eval(m, right, bound)?;
            match op.as_str() {
                "==" | "!=" => {
                    let eq = match (l.int(), r.int()) {
                        (Some(a), Some(b)) => a == b,
                        _ => l.key() == r.key(),
                    };
                    CV::B(eq == (op == "=="))
                }
                _ => {
                    let (a, b) = (
                        l.int().ok_or("not an integer")?,
                        r.int().ok_or("not an integer")?,
                    );
                    match op.as_str() {
                        "<" => CV::B(a < b),
                        "<=" => CV::B(a <= b),
                        ">" => CV::B(a > b),
                        ">=" => CV::B(a >= b),
                        "+" => CV::U(a + b),
                        "-" => CV::U(a - b),
                        "*" => CV::U(a * b),
                        other => return Err(format!("operator {other} is not supported")),
                    }
                }
            }
        }
        other => return Err(format!("{other} is not supported")),
    })
}

/// Whether indexing `object` once more reaches a value (so a missing entry
/// is zero, not an empty sub-map).
fn is_leaf(m: &Machine, object: &Node) -> bool {
    let mut depth = 1;
    let mut n = object;
    while let Node::Index { object, .. } = n {
        depth += 1;
        n = object;
    }
    let Node::Identifier(name) = n else {
        return false;
    };
    match m.plan.state(name).map(|si| &m.plan.states[si].ty) {
        Some(StateTy::Map { keys, .. }) => keys.len() == depth,
        _ => false,
    }
}
