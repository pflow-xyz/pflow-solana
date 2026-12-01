//! The schema's type strings, read as the on-chain types they become.
//!
//! A tokenmodel schema writes Solidity-flavoured types (`uint256`,
//! `address`, `map[address]map[address]uint256`). On Solana these become:
//!
//! | schema            | Solana program | reference [`crate::harness::Machine`] |
//! |-------------------|----------------|---------------------------------------|
//! | `uint256`, `int`  | `u64`          | `i128`, rejected outside `0..=u64::MAX` |
//! | `address`         | `Pubkey`       | a key name (`"k1"`, `"zero"`)          |
//! | `bool`            | `bool`         | `bool`                                 |
//! | `map[K]V`         | one PDA per entry, seeds `[state, k1, k2, ..]` | a sorted map |
//!
//! `uint256` narrows to `u64` on purpose: it is what SPL Token uses for
//! amounts, and every arithmetic step is checked, so a value that would not
//! fit is a rejected instruction on both sides rather than a silent wrap.

use std::fmt;

/// A leaf type: what one account field, argument or map value holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ty {
    U64,
    Pubkey,
    Bool,
}

impl Ty {
    /// Parses a leaf type string from a schema.
    pub fn parse(s: &str) -> Result<Ty, String> {
        match s.trim() {
            "" | "uint256" | "uint" | "uint64" | "u64" | "int" | "int256" | "uint128" => {
                Ok(Ty::U64)
            }
            "address" | "pubkey" | "Pubkey" => Ok(Ty::Pubkey),
            "bool" => Ok(Ty::Bool),
            other => Err(format!(
                "type {other:?} has no Solana mapping (supported: uint256, address, bool and map[K]V of them)"
            )),
        }
    }

    /// The Rust type in the generated program.
    pub fn rust(self) -> &'static str {
        match self {
            Ty::U64 => "u64",
            Ty::Pubkey => "Pubkey",
            Ty::Bool => "bool",
        }
    }

    /// The Rust expression for this type's zero value.
    pub fn rust_default(self) -> &'static str {
        match self {
            Ty::U64 => "0",
            Ty::Pubkey => "Pubkey::default()",
            Ty::Bool => "false",
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.rust())
    }
}

/// The shape of a state: a token count, a scalar, or a map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateTy {
    /// A token-counting place (`kind: token`), fired by the Petri-net rule.
    Token,
    /// A single data value, kept on the marking account.
    Scalar(Ty),
    /// `map[K1]...map[Kn]V`, one PDA per full key.
    Map { keys: Vec<Ty>, value: Ty },
}

impl StateTy {
    /// Parses a data state's type string (`map[address]map[address]uint256`).
    pub fn parse_data(s: &str) -> Result<StateTy, String> {
        let mut rest = s.trim();
        let mut keys = Vec::new();
        while let Some(inner) = rest.strip_prefix("map[") {
            let close = inner
                .find(']')
                .ok_or_else(|| format!("type {s:?}: unclosed map key"))?;
            keys.push(Ty::parse(&inner[..close])?);
            rest = &inner[close + 1..];
        }
        let value = Ty::parse(rest)?;
        if keys.is_empty() {
            Ok(StateTy::Scalar(value))
        } else {
            Ok(StateTy::Map { keys, value })
        }
    }

    /// The type a fully-indexed read of this state yields.
    pub fn value_ty(&self) -> Ty {
        match self {
            StateTy::Token => Ty::U64,
            StateTy::Scalar(t) => *t,
            StateTy::Map { value, .. } => *value,
        }
    }
}

/// `tokenId` -> `token_id`, `totalSupply` -> `total_supply`.
pub fn snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c == '-' || c == ' ' || c == '.' {
            out.push('_');
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() {
            if prev_lower {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            prev_lower = false;
        } else {
            out.push(c);
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        }
    }
    // Rust keywords a schema might plausibly use as a name.
    match out.as_str() {
        "type" | "self" | "match" | "move" | "ref" | "impl" | "fn" | "mod" | "use" | "where"
        | "loop" | "box" | "crate" | "super" | "struct" | "enum" | "trait" | "const" | "static"
        | "mut" | "pub" | "in" | "as" | "if" | "else" | "for" | "while" | "let" => {
            format!("r#{out}")
        }
        _ => out,
    }
}

/// `transferFrom` -> `TransferFrom`, `erc20` -> `Erc20`.
pub fn camel(s: &str) -> String {
    let mut out = String::new();
    let mut up = true;
    for c in s.chars() {
        if c == '_' || c == '-' || c == ' ' || c == '.' {
            up = true;
            continue;
        }
        if up {
            out.push(c.to_ascii_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_maps() {
        assert_eq!(
            StateTy::parse_data("map[address]map[address]uint256").unwrap(),
            StateTy::Map {
                keys: vec![Ty::Pubkey, Ty::Pubkey],
                value: Ty::U64
            }
        );
        assert_eq!(
            StateTy::parse_data("uint256").unwrap(),
            StateTy::Scalar(Ty::U64)
        );
        assert!(StateTy::parse_data("map[uint256]VestingSchedule").is_err());
    }

    #[test]
    fn case_conversions() {
        assert_eq!(snake("tokenId"), "token_id");
        assert_eq!(snake("totalSupply"), "total_supply");
        assert_eq!(snake("safeBatchTransferFrom"), "safe_batch_transfer_from");
        assert_eq!(snake("erc20"), "erc20");
        assert_eq!(camel("transferFrom"), "TransferFrom");
        assert_eq!(camel("erc1155"), "Erc1155");
    }
}
