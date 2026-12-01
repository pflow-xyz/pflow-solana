//! The schema's type strings, read as the on-chain types they become.
//!
//! A tokenmodel schema writes Solidity-flavoured types (`uint256`,
//! `address`, `map[address]map[address]uint256`). On Solana these become:
//!
//! | schema                 | Solana program                      |
//! |------------------------|-------------------------------------|
//! | `uint256`, `int`, ...  | `u64`, held to `0..=i64::MAX`       |
//! | `address`              | `Pubkey`                            |
//! | `bool`                 | `bool`                              |
//! | `bytes32`              | `[u8; 32]`                          |
//! | a declared struct      | a Borsh struct, every field zero by default |
//! | `map[K]V`              | one PDA per entry, seeds `[state, k1, k2, ..]` |
//!
//! Integers stay within `int64`, as `pflow_tokenmodel::firing` (and CEL)
//! keep them: a value an arc would push past `i64::MAX` is `Overflow`, one
//! it would take below zero is `Underflow`, on every backend alike. `u64`
//! is what SPL Token uses for amounts.
//!
//! Instruction arguments can also be `Vec<u64>` (a batch arc's `ids` and
//! `values`) and `Vec<u8>` (a callback's `data`, a verifier's `proof`).

use std::fmt;

/// A leaf type: what one account field, argument or map value holds.
/// `Struct(i)` is the plan's `i`-th declared struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ty {
    U64,
    Pubkey,
    Bool,
    Bytes32,
    Struct(usize),
    /// `Vec<u64>`: the array a batch arc zips (arguments only).
    VecU64,
    /// `Vec<u8>`: opaque bytes (arguments only).
    Bytes,
    /// `String`: a genesis parameter only (ERC-20 `name`, ERC-721
    /// `baseURI`), kept on the `Metadata` account for the declared views.
    Str,
}

impl Ty {
    /// Parses a scalar type string from a schema; `structs` are the
    /// schema's declared struct names, in order.
    pub fn parse(s: &str, structs: &[String]) -> Result<Ty, String> {
        let s = s.trim();
        match s {
            "" | "int" => Ok(Ty::U64),
            "address" | "pubkey" | "Pubkey" => Ok(Ty::Pubkey),
            "bool" => Ok(Ty::Bool),
            "bytes32" => Ok(Ty::Bytes32),
            "uint256[]" | "uint[]" | "uint64[]" => Ok(Ty::VecU64),
            n if n.starts_with("uint") || n.starts_with("int") || n == "u64" => {
                if n.ends_with("[]") {
                    Err(format!("type {n:?} has no Solana mapping"))
                } else {
                    Ok(Ty::U64)
                }
            }
            n => match structs.iter().position(|x| x == n) {
                Some(i) => Ok(Ty::Struct(i)),
                None => Err(format!(
                    "type {n:?} has no Solana mapping (supported: integers, address, bool, bytes32, declared structs and map[K]V of them)"
                )),
            },
        }
    }

    pub fn is_numeric(self) -> bool {
        self == Ty::U64
    }

    /// Whether the type can be a map key (a PDA seed).
    pub fn is_key(self) -> bool {
        matches!(self, Ty::U64 | Ty::Pubkey | Ty::Bool | Ty::Bytes32)
    }

    /// The Rust type in the generated program; `structs` names the
    /// declared structs' Rust types.
    pub fn rust(self, structs: &[String]) -> String {
        match self {
            Ty::U64 => "u64".into(),
            Ty::Pubkey => "Pubkey".into(),
            Ty::Bool => "bool".into(),
            Ty::Bytes32 => "[u8; 32]".into(),
            Ty::Struct(i) => structs[i].clone(),
            Ty::VecU64 => "Vec<u64>".into(),
            Ty::Bytes => "Vec<u8>".into(),
            Ty::Str => "String".into(),
        }
    }

    /// The Rust expression for this type's zero value.
    pub fn rust_default(self, structs: &[String]) -> String {
        match self {
            Ty::U64 => "0".into(),
            Ty::Pubkey => "Pubkey::default()".into(),
            Ty::Bool => "false".into(),
            Ty::Bytes32 => "[0u8; 32]".into(),
            Ty::Struct(i) => format!("{}::default()", structs[i]),
            Ty::VecU64 | Ty::Bytes => "Vec::new()".into(),
            Ty::Str => "String::new()".into(),
        }
    }

    /// The name the generated test spec uses (`spec.json`).
    pub fn spec(self, structs: &[String]) -> String {
        match self {
            Ty::U64 => "u64".into(),
            Ty::Pubkey => "address".into(),
            Ty::Bool => "bool".into(),
            Ty::Bytes32 => "bytes32".into(),
            Ty::Struct(i) => format!("struct:{}", structs[i]),
            Ty::VecU64 => "vec_u64".into(),
            Ty::Bytes => "bytes".into(),
            Ty::Str => "string".into(),
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::U64 => f.write_str("u64"),
            Ty::Pubkey => f.write_str("Pubkey"),
            Ty::Bool => f.write_str("bool"),
            Ty::Bytes32 => f.write_str("bytes32"),
            Ty::Struct(i) => write!(f, "struct#{i}"),
            Ty::VecU64 => f.write_str("Vec<u64>"),
            Ty::Bytes => f.write_str("Vec<u8>"),
            Ty::Str => f.write_str("String"),
        }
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
    pub fn parse_data(s: &str, structs: &[String]) -> Result<StateTy, String> {
        let mut rest = s.trim();
        let mut keys = Vec::new();
        while let Some(inner) = rest.strip_prefix("map[") {
            let close = inner
                .find(']')
                .ok_or_else(|| format!("type {s:?}: unclosed map key"))?;
            let k = Ty::parse(&inner[..close], structs)?;
            if !k.is_key() {
                return Err(format!("type {s:?}: {k} cannot be a map key"));
            }
            keys.push(k);
            rest = &inner[close + 1..];
        }
        let value = Ty::parse(rest, structs)?;
        if matches!(value, Ty::VecU64 | Ty::Bytes | Ty::Str) {
            return Err(format!("type {s:?}: an array cannot be stored"));
        }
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
        if c == '-' || c == ' ' || c == '.' || c == '/' {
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
        if c == '_' || c == '-' || c == ' ' || c == '.' || c == '/' {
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

/// A field name without its raw-identifier prefix (`r#end` -> `end`).
pub fn bare(field: &str) -> &str {
    field.trim_start_matches("r#")
}

/// Parses `0x` and 64 hex digits.
pub fn parse_bytes32(s: &str) -> Option<[u8; 32]> {
    let h = s.strip_prefix("0x")?;
    if h.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_maps() {
        let structs = vec!["VestingSchedule".to_string()];
        assert_eq!(
            StateTy::parse_data("map[address]map[address]uint256", &structs).unwrap(),
            StateTy::Map {
                keys: vec![Ty::Pubkey, Ty::Pubkey],
                value: Ty::U64
            }
        );
        assert_eq!(
            StateTy::parse_data("uint256", &structs).unwrap(),
            StateTy::Scalar(Ty::U64)
        );
        assert_eq!(
            StateTy::parse_data("map[uint256]VestingSchedule", &structs).unwrap(),
            StateTy::Map {
                keys: vec![Ty::U64],
                value: Ty::Struct(0)
            }
        );
        assert_eq!(
            StateTy::parse_data("map[bytes32]map[address]bool", &structs).unwrap(),
            StateTy::Map {
                keys: vec![Ty::Bytes32, Ty::Pubkey],
                value: Ty::Bool
            }
        );
        assert!(StateTy::parse_data("map[string]bool", &structs).is_err());
        assert!(StateTy::parse_data("map[uint256]Unknown", &structs).is_err());
    }

    #[test]
    fn case_conversions() {
        assert_eq!(snake("tokenId"), "token_id");
        assert_eq!(snake("totalSupply"), "total_supply");
        assert_eq!(snake("safeBatchTransferFrom"), "safe_batch_transfer_from");
        assert_eq!(snake("erc20"), "erc20");
        assert_eq!(camel("transferFrom"), "TransferFrom");
        assert_eq!(camel("erc1155"), "Erc1155");
        assert_eq!(camel("pflow/ERC20"), "PflowERC20");
    }

    #[test]
    fn bytes32_literals() {
        let z = parse_bytes32(&format!("0x{}", "00".repeat(32))).unwrap();
        assert_eq!(z, [0u8; 32]);
        assert!(parse_bytes32("0x12").is_none());
    }
}
