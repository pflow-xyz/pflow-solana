//! A schema, resolved into what each instruction must do.
//!
//! [`Plan::new`] reads a `pflow_tokenmodel::Schema` once and decides
//! everything the code generator and the test spec need: the instruction
//! arguments and their types, the map entries (PDAs) an instruction touches,
//! the access check, the guard clauses with every name resolved, the
//! declared bindings and how the program computes each one, the arc effects
//! in firing order, and the event.
//!
//! # Firing semantics
//!
//! A program fires a transition the way `pflow_tokenmodel::firing` does
//! (the rule pflow-cel, pflow-solidity and pflow-cosmwasm are held to):
//!
//! 1. the arguments are well formed: every integer within `0..=i64::MAX`;
//! 2. (a) the transition is enabled: every normal or read arc from a token
//!    place finds its weight, no inhibitor arc does, and no token place
//!    would end above its capacity;
//! 3. the access modifier holds (`onlyOwner`, `onlyRole(R)`), else the
//!    OpenZeppelin error (`OwnableUnauthorizedAccount`,
//!    `AccessControlUnauthorizedAccount`);
//! 4. (b) the guard holds, evaluated as CEL evaluates it: int64 arithmetic,
//!    an overflow or a division by zero is an error, and `&&`/`||` are
//!    commutative over errors (`error && false` is `false`). A false clause
//!    fails with its own error; a guard that is only erroneous fails with
//!    `PflowGuardError`. A clause that reads a receiver hook's answer is
//!    checked after the effect and the hook (OpenZeppelin's order);
//! 5. (c) the effect, inputs then outputs, each in arc order: a numeric
//!    place adds (output) or subtracts (input) the arc's value, refusing to
//!    leave `0..=i64::MAX`; any other place is assigned (output) or cleared
//!    to its zero (input). A batch arc applies once per element of its
//!    array arguments.
//!
//! A value-less arc, in a legacy net, carries `to` into an address place,
//! `isApproved` into a bool place, its weight into a numeric place that
//! declares one and `amount` otherwise ([`normalize`]).

use std::collections::{BTreeMap, HashMap};

use pflow_tokenmodel::guard::Node;
use pflow_tokenmodel::schema::BindingSource;
use pflow_tokenmodel::{acl, ArcType, Schema};

use crate::expr::{self, BinOp, Expr};
use crate::types::{camel, parse_bytes32, snake, StateTy, Ty};

/// Argument order, shared with go-pflow's Solidity `formatParams` so the
/// two backends' signatures read the same; unknown names follow, sorted.
const PARAM_ORDER: &[&str] = &[
    "role",
    "account",
    "callerConfirmation",
    "newOwner",
    "from",
    "to",
    "owner",
    "shareOwner",
    "spender",
    "operator",
    "receiver",
    "beneficiary",
    "user",
    "id",
    "ids",
    "tokenId",
    "amount",
    "value",
    "values",
    "current",
    "assets",
    "shares",
    "allowanceSpent",
    "approved",
    "isApproved",
];

/// A literal value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lit {
    Int(i64),
    Bool(bool),
    /// `address(0)`: `Pubkey::default()`.
    ZeroAddress,
    Bytes32([u8; 32]),
}

impl Lit {
    pub fn ty(&self) -> Ty {
        match self {
            Lit::Int(_) => Ty::U64,
            Lit::Bool(_) => Ty::Bool,
            Lit::ZeroAddress => Ty::Pubkey,
            Lit::Bytes32(_) => Ty::Bytes32,
        }
    }
}

/// A genesis value: a literal or a deployment parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitVal {
    Lit(Lit),
    Genesis(usize),
}

#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<FieldDef>,
}

#[derive(Debug, Clone)]
pub struct FieldDef {
    pub name: String,
    pub field: String,
    pub ty: Ty,
}

#[derive(Debug, Clone)]
pub struct StatePlan {
    pub id: String,
    pub field: String,
    pub ty: StateTy,
    /// A token or scalar state's initial value; `None` is zero.
    pub initial: Option<InitVal>,
    pub exported: bool,
    /// A token place's capacity; zero is unbounded.
    pub capacity: u64,
}

/// One initial map entry, written by `initialize`.
#[derive(Debug, Clone)]
pub struct InitEntry {
    pub state: usize,
    pub keys: Vec<InitVal>,
    pub value: InitVal,
    /// Its account's field name in `Initialize`.
    pub field: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// A free variable of the net: arc key, arc value or guard name.
    Net,
    /// The bytes a receiver callback is handed (`data`).
    CallbackData,
    /// The proof a verifier binding checks.
    Proof,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub field: String,
    pub ty: Ty,
    pub kind: ParamKind,
}

/// One key of a map entry, as the instruction knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRef {
    Caller,
    Param(usize),
    /// The current value of another entry (`operators[owners[tokenId]]`).
    Slot(usize),
    Lit(Lit),
}

/// A map entry an instruction reads or writes: one PDA account.
#[derive(Debug, Clone)]
pub struct Slot {
    pub state: usize,
    pub keys: Vec<KeyRef>,
    /// The account's field name in the `#[derive(Accounts)]` struct.
    pub field: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenCheckKind {
    /// Normal input arc: needs `>= weight`, consumes it.
    Consume,
    /// Read arc: needs `>= weight`, consumes nothing.
    Read,
    /// Inhibitor arc: needs `< weight`.
    Inhibit,
}

#[derive(Debug, Clone)]
pub struct TokenCheck {
    pub state: usize,
    pub weight: u64,
    pub kind: TokenCheckKind,
}

#[derive(Debug, Clone)]
pub enum Target {
    Scalar(usize),
    Slot(usize),
}

/// The value a data arc carries.
#[derive(Debug, Clone)]
pub enum ArcVal {
    Param(usize),
    Caller,
    Lit(Lit),
    /// The current element of a batch arc's array argument.
    Elem(usize),
    /// An input arc on a non-numeric place: it only clears.
    None,
}

/// A batch arc's key.
#[derive(Debug, Clone)]
pub enum BatchKey {
    One(KeyRef),
    Elem(usize),
}

#[derive(Debug, Clone)]
pub enum Op {
    /// A data arc on a scalar or one map entry.
    Data {
        input: bool,
        target: Target,
        value: ArcVal,
    },
    /// A batch arc: once per element of its array arguments.
    Batch {
        input: bool,
        state: usize,
        keys: Vec<BatchKey>,
        value: ArcVal,
        /// The array arguments it zips.
        arrays: Vec<usize>,
    },
}

/// A guard expression with every name resolved and typed.
#[derive(Debug, Clone)]
pub enum RExpr {
    /// `l op r`; `operand` is the type both sides share.
    Bin {
        op: BinOp,
        l: Box<RExpr>,
        r: Box<RExpr>,
        operand: Ty,
    },
    Not(Box<RExpr>),
    Param(usize),
    Caller,
    /// A scalar data state or a token state on the marking account.
    Marking(usize),
    Slot(usize),
    Lit(Lit),
    /// A struct field: `struct_` is the struct, `field` its field index.
    Field {
        obj: Box<RExpr>,
        struct_: usize,
        field: usize,
    },
    /// `len(param)`.
    Len(usize),
    /// A declared binding.
    Binding(usize),
}

#[derive(Debug, Clone)]
pub struct Clause {
    /// The clause as written (after desugaring the ACL built-ins).
    pub src: String,
    pub expr: RExpr,
    /// Its error variant: an OpenZeppelin error the standard names for it,
    /// else `PflowGuardFalse` (logged with the clause's index).
    pub error: String,
    /// The error's arguments (OpenZeppelin's, as the standard maps them; the
    /// clause's 1-based index for `PflowGuardFalse`), logged before the
    /// program returns the error.
    pub args: Vec<(RExpr, Ty)>,
    /// Whether the clause reads a receiver hook's answer: it is checked
    /// after the effect and the hook's CPI, as OpenZeppelin calls the hook
    /// after its writes.
    pub deferred: bool,
}

#[derive(Debug, Clone)]
pub struct AccessPlan {
    /// `onlyOwner` or `onlyRole`.
    pub modifier: &'static str,
    pub src: String,
    pub expr: RExpr,
    pub error: String,
    /// The error's arguments: the caller, and for `onlyRole` the role.
    pub args: Vec<(RExpr, Ty)>,
}

/// A view a program computes over its own accounts.
#[derive(Debug, Clone)]
pub enum View {
    /// OZ ERC-4626 `maxWithdraw(owner)`: `_convertToAssets(balanceOf(owner),
    /// Floor)` = `balance * (totalAssets + 1) / (totalSupply + 1)`.
    MaxWithdraw {
        balance: usize,
        assets: usize,
        supply: usize,
    },
    /// OZ ERC-4626 `maxRedeem(owner)`: `balanceOf(owner)`.
    MaxRedeem { balance: usize },
    /// EIP-5725 `vestedPayout(tokenId)` at the Clock's time.
    Vested { schedule: usize },
}

/// ERC-2612 `permit`: the owner's ed25519 signature over the permit
/// digest, checked through the instructions sysvar.
#[derive(Debug, Clone)]
pub struct Permit {
    pub owner: usize,
    pub spender: usize,
    pub value: usize,
    pub deadline: usize,
    /// The `nonces[owner]` entry.
    pub nonce: usize,
}

/// A receiver hook: a CPI to the receiver program.
#[derive(Debug, Clone)]
pub struct Callback {
    /// The argument naming the receiver (`to`, `spender`).
    pub receiver: usize,
    pub method: String,
    pub selector: [u8; 4],
    /// Whether an account that is not a program accepts (ERC-721/1155: an
    /// EOA accepts; ERC-1363: the receiver must be a contract).
    pub eoa_accepts: bool,
    /// What the hook is handed, Borsh-encoded, in order.
    pub payload: Vec<RExpr>,
    pub data: Option<usize>,
    /// Its account's field name.
    pub field: String,
}

#[derive(Debug, Clone)]
pub enum BindingSrc {
    Clock,
    View(View),
    Signature(Permit),
    Callback(Callback),
    Verifier { proof: usize },
}

#[derive(Debug, Clone)]
pub struct BindingPlan {
    pub name: String,
    pub field: String,
    pub ty: Ty,
    pub source: BindingSrc,
    pub call: String,
}

#[derive(Debug, Clone)]
pub enum EventPlan {
    /// A declared schema event, its fields from `event_bindings`.
    Declared {
        name: String,
        fields: Vec<(String, String, Ty, RExpr)>,
    },
    /// A net without declared events: `{Action}Event { seq, caller, args }`.
    Legacy,
}

/// An event emitted after the declared one, when `when` holds
/// (`Action.emits`: EIP-5192 `Locked` on a locking `safeMint`).
#[derive(Debug, Clone)]
pub struct EmitPlan {
    pub name: String,
    pub fields: Vec<(String, String, Ty, RExpr)>,
    pub when: Option<RExpr>,
}

/// An event the deployment emits (`Schema.genesis_events`), every field a
/// literal (`RoleAdminChanged(MINTER_ROLE, 0, 0)`).
#[derive(Debug, Clone)]
pub struct GenesisEvent {
    pub name: String,
    pub fields: Vec<(String, String, Ty, Lit)>,
}

/// An event struct the program declares: its fields' names and types.
#[derive(Debug, Clone)]
pub struct EventDef {
    pub name: String,
    pub fields: Vec<(String, String, Ty)>,
}

/// What a declared view returns.
#[derive(Debug, Clone)]
pub enum ViewValue {
    /// A genesis parameter (`$name`, `$decimals`).
    Genesis(usize),
    /// OpenZeppelin's `tokenURI`: the base followed by the decimal id, or
    /// the empty string when the base is empty (`concat($baseURI, tokenId)`).
    ConcatId { base: usize, param: usize },
}

/// A declared read-only function (`Schema.views`), as a view instruction
/// that returns its value as return data.
#[derive(Debug, Clone)]
pub struct ViewPlan {
    pub name: String,
    /// A pseudo action holding the view's parameters and the entries its
    /// requirement reads.
    pub ap: ActionPlan,
    /// The schema's return type (`string`, `uint8`, `uint256`).
    pub returns: String,
    pub value: ViewValue,
    /// `require`, and the error it fails with.
    pub require: Option<(String, RExpr, String)>,
    /// The error's arguments, logged before it is returned.
    pub require_args: Vec<(RExpr, Ty)>,
}

impl ViewPlan {
    /// The Rust return type.
    pub fn rust_ret(&self) -> &'static str {
        match self.returns.as_str() {
            "string" => "String",
            "uint8" => "u8",
            "bool" => "bool",
            _ => "u64",
        }
    }

    pub fn spec_ret(&self) -> &'static str {
        match self.returns.as_str() {
            "string" => "string",
            "uint8" => "u8",
            "bool" => "bool",
            _ => "u64",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionPlan {
    pub id: String,
    pub fn_name: String,
    pub camel: String,
    pub params: Vec<Param>,
    pub slots: Vec<Slot>,
    pub bindings: Vec<BindingPlan>,
    pub access: Option<AccessPlan>,
    pub guard: String,
    pub clauses: Vec<Clause>,
    pub checks: Vec<TokenCheck>,
    /// Net token change per token state, in state order.
    pub token_delta: Vec<(usize, i64)>,
    pub ops: Vec<Op>,
    pub event: EventPlan,
    /// Events emitted after the declared one, each when its condition holds.
    pub emits: Vec<EmitPlan>,
}

impl ActionPlan {
    pub fn param(&self, name: &str) -> Option<usize> {
        self.params.iter().position(|p| p.name == name)
    }

    pub fn binding(&self, name: &str) -> Option<usize> {
        self.bindings.iter().position(|b| b.name == name)
    }

    pub fn needs_clock(&self) -> bool {
        self.bindings.iter().any(|b| {
            matches!(
                b.source,
                BindingSrc::Clock | BindingSrc::View(View::Vested { .. })
            )
        })
    }

    /// Whether the instruction reads the `Metadata` account (ERC-2612's
    /// domain name).
    pub fn needs_metadata(&self, plan: &Plan) -> bool {
        self.needs_instructions() && plan.meta_name().is_some()
    }

    pub fn needs_instructions(&self) -> bool {
        self.bindings
            .iter()
            .any(|b| matches!(b.source, BindingSrc::Signature(_)))
    }

    pub fn callbacks(&self) -> impl Iterator<Item = &Callback> {
        self.bindings.iter().filter_map(|b| match &b.source {
            BindingSrc::Callback(c) => Some(c),
            _ => None,
        })
    }

    /// Slots an op writes.
    pub fn written_slots(&self) -> Vec<usize> {
        let mut v = Vec::new();
        for op in &self.ops {
            if let Op::Data {
                target: Target::Slot(s),
                ..
            } = op
            {
                if !v.contains(s) {
                    v.push(*s);
                }
            }
        }
        v
    }

    pub fn has_batch(&self) -> bool {
        self.ops.iter().any(|o| matches!(o, Op::Batch { .. }))
    }
}

/// What an error variant means, for the conformance verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// An input or read arc lacks its tokens.
    InsufficientTokens,
    /// An inhibitor arc holds its weight.
    Inhibited,
    CapacityExceeded,
    Underflow,
    Overflow,
    WrongAccount,
    MalformedBindings,
    GuardError,
    /// The access modifier failed.
    Unauthorized,
    /// A guard clause is false.
    GuardFalse,
    /// Declared by the standard but raised by no check.
    Declared,
}

impl ErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::InsufficientTokens => "insufficient_tokens",
            ErrorKind::Inhibited => "inhibited",
            ErrorKind::CapacityExceeded => "capacity_exceeded",
            ErrorKind::Underflow => "underflow",
            ErrorKind::Overflow => "overflow",
            ErrorKind::WrongAccount => "wrong_account",
            ErrorKind::MalformedBindings => "malformed_bindings",
            ErrorKind::GuardError => "guard_error",
            ErrorKind::Unauthorized => "unauthorized",
            ErrorKind::GuardFalse => "guard_false",
            ErrorKind::Declared => "declared",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ErrorDef {
    pub name: String,
    pub msg: String,
    pub kind: ErrorKind,
}

#[derive(Debug, Clone)]
pub struct Plan {
    /// The net id (`pflow/ERC20`, or the program name for a local net).
    pub net_id: String,
    pub name: String,
    pub version: String,
    pub crate_name: String,
    pub camel: String,
    pub structs: Vec<StructDef>,
    pub states: Vec<StatePlan>,
    pub genesis: Vec<Param>,
    pub init_entries: Vec<InitEntry>,
    pub actions: Vec<ActionPlan>,
    pub constraints: Vec<(String, String)>,
    pub errors: Vec<ErrorDef>,
    /// Genesis parameters kept on the `Metadata` account, for the views
    /// (and ERC-2612's domain name): indices into `genesis`.
    pub meta: Vec<usize>,
    pub views: Vec<ViewPlan>,
    /// ERC-165 interfaces `supports_interface` reports: name, id.
    pub interfaces: Vec<(String, [u8; 4])>,
    pub genesis_events: Vec<GenesisEvent>,
    /// Every declared event the program emits, by name.
    pub events: Vec<EventDef>,
}

/// The fixed error variants, first; their order is their Anchor error code
/// (6000 + index). The `Pflow*` names are the pflow firing-rule kinds every
/// backend reports under the same name (pflow-solidity's custom errors);
/// `WrongAccount` and `StringTooLong` are this backend's own.
pub const BASE_ERRORS: &[(&str, &str, ErrorKind)] = &[
    (
        "PflowInsufficientTokens",
        "an input or read arc's place holds fewer tokens than its weight",
        ErrorKind::InsufficientTokens,
    ),
    (
        "PflowInhibited",
        "an inhibitor arc's place holds its weight or more",
        ErrorKind::Inhibited,
    ),
    (
        "PflowCapacityExceeded",
        "a token place would exceed its capacity",
        ErrorKind::CapacityExceeded,
    ),
    (
        "PflowUnderflow",
        "a place would go below zero",
        ErrorKind::Underflow,
    ),
    (
        "PflowOverflow",
        "a place would exceed int64",
        ErrorKind::Overflow,
    ),
    (
        "WrongAccount",
        "account does not match its PDA seeds, owner or argument",
        ErrorKind::WrongAccount,
    ),
    (
        "PflowMalformedBindings",
        "an argument is outside int64, or batch arrays differ in length",
        ErrorKind::MalformedBindings,
    ),
    (
        "PflowGuardError",
        "the guard has no value: an int64 overflow or a division by zero",
        ErrorKind::GuardError,
    ),
    (
        "PflowGuardFalse",
        "a guard clause the standard names no error for is false (the program logs PflowGuardFalse(<clause>))",
        ErrorKind::GuardFalse,
    ),
    (
        "StringTooLong",
        "a genesis string is longer than the Metadata account holds",
        ErrorKind::MalformedBindings,
    ),
];

/// The error of a false clause the standard names no error for.
pub const GUARD_FALSE: &str = "PflowGuardFalse";

impl Plan {
    pub fn state(&self, id: &str) -> Option<usize> {
        self.states.iter().position(|s| s.id == id)
    }

    pub fn struct_names(&self) -> Vec<String> {
        self.structs.iter().map(|s| s.name.clone()).collect()
    }

    pub fn rust_ty(&self, t: Ty) -> String {
        t.rust(&self.struct_names())
    }

    pub fn spec_ty(&self, t: Ty) -> String {
        t.spec(&self.struct_names())
    }

    /// The `name` genesis parameter, when it is on the `Metadata` account:
    /// ERC-2612's EIP-712 domain name.
    pub fn meta_name(&self) -> Option<usize> {
        self.meta
            .iter()
            .copied()
            .find(|g| self.genesis[*g].name == "name" && self.genesis[*g].ty == Ty::Str)
    }

    pub fn error_code(&self, name: &str) -> Option<u32> {
        self.errors
            .iter()
            .position(|e| e.name == name)
            .map(|i| 6000 + i as u32)
    }

    pub fn error_kind(&self, name: &str) -> Option<ErrorKind> {
        self.errors.iter().find(|e| e.name == name).map(|e| e.kind)
    }

    /// Resolves a local schema (no standard around it).
    pub fn from_schema(schema: &Schema) -> Result<Plan, String> {
        Plan::new(schema, &schema.name, &BTreeMap::new())
    }

    /// Resolves `schema`, the net `net_id`, whose standard keys
    /// OpenZeppelin errors by element id in `element_refs`.
    pub fn new(
        schema: &Schema,
        net_id: &str,
        element_refs: &BTreeMap<String, Vec<String>>,
    ) -> Result<Plan, String> {
        let schema = &normalize(schema);
        let struct_names: Vec<String> = schema.types.iter().map(|t| t.name.clone()).collect();
        let mut structs = Vec::new();
        for t in &schema.types {
            let mut fields = Vec::new();
            for f in &t.fields {
                let ty = Ty::parse(&f.typ, &struct_names)
                    .map_err(|e| format!("struct {}.{}: {e}", t.name, f.name))?;
                if matches!(ty, Ty::Struct(_) | Ty::VecU64 | Ty::Bytes) {
                    return Err(format!(
                        "struct {}.{}: nested structs and arrays are not supported",
                        t.name, f.name
                    ));
                }
                fields.push(FieldDef {
                    name: f.name.clone(),
                    field: snake(&f.name),
                    ty,
                });
            }
            structs.push(StructDef {
                name: camel(&t.name),
                fields,
            });
        }

        let mut genesis = Vec::new();
        for g in &schema.genesis {
            let ty = if g.typ.trim() == "string" {
                Ty::Str
            } else {
                Ty::parse(&g.typ, &struct_names).map_err(|e| format!("genesis {}: {e}", g.name))?
            };
            if !ty.is_key() && ty != Ty::Str {
                return Err(format!("genesis {}: {ty} is not supported", g.name));
            }
            genesis.push(Param {
                name: g.name.clone(),
                field: snake(&g.name),
                ty,
                kind: ParamKind::Net,
            });
        }
        let genesis_idx = |name: &str| genesis.iter().position(|g: &Param| g.name == name);

        let mut states = Vec::new();
        let mut init_entries = Vec::new();
        for st in &schema.states {
            let ty = if st.is_token() {
                StateTy::Token
            } else {
                StateTy::parse_data(&st.typ, &struct_names)
                    .map_err(|e| format!("state {}: {e}", st.id))?
            };
            if st.capacity < 0 {
                return Err(format!("state {}: negative capacity", st.id));
            }
            if st.capacity > 0 && ty != StateTy::Token {
                return Err(format!(
                    "state {}: only a token place has a capacity",
                    st.id
                ));
            }
            let si = states.len();
            let initial = match (&ty, &st.initial) {
                (StateTy::Token, _) => {
                    let n = st.initial_tokens();
                    if n < 0 {
                        return Err(format!("state {}: negative initial tokens", st.id));
                    }
                    (n > 0).then_some(InitVal::Lit(Lit::Int(n)))
                }
                (StateTy::Scalar(t), Some(v)) if !v.is_null() => {
                    let iv = init_val(v, *t, &genesis_idx, &genesis)
                        .map_err(|e| format!("state {} initial: {e}", st.id))?;
                    Some(iv)
                }
                (StateTy::Map { keys, value }, Some(v)) if !v.is_null() => {
                    let mut out = Vec::new();
                    flatten_initial(
                        v,
                        keys,
                        *value,
                        &mut Vec::new(),
                        &mut out,
                        &genesis_idx,
                        &genesis,
                    )
                    .map_err(|e| format!("state {} initial: {e}", st.id))?;
                    for (ks, val) in out {
                        let n = init_entries
                            .iter()
                            .filter(|e: &&InitEntry| e.state == si)
                            .count();
                        init_entries.push(InitEntry {
                            state: si,
                            keys: ks,
                            value: val,
                            field: format!("init_{}_{n}", snake(&st.id).trim_start_matches("r#")),
                        });
                    }
                    None
                }
                _ => None,
            };
            states.push(StatePlan {
                id: st.id.clone(),
                field: snake(&st.id),
                ty,
                initial,
                exported: st.exported,
                capacity: st.capacity as u64,
            });
        }

        let mut plan = Plan {
            net_id: net_id.to_string(),
            name: schema.name.clone(),
            version: schema.version.clone(),
            crate_name: crate_name(net_id, &schema.name),
            camel: camel(&crate_name(net_id, &schema.name)),
            structs,
            states,
            genesis,
            init_entries,
            actions: Vec::new(),
            constraints: schema
                .constraints
                .iter()
                .map(|c| (c.id.clone(), c.expr.clone()))
                .collect(),
            errors: Vec::new(),
            meta: Vec::new(),
            views: Vec::new(),
            interfaces: Vec::new(),
            genesis_events: Vec::new(),
            events: Vec::new(),
        };

        // Errors: the fixed ones, then the standard's own (OpenZeppelin's),
        // then one per guard clause the standard names no error for.
        let mut errors: Vec<ErrorDef> = BASE_ERRORS
            .iter()
            .map(|(n, m, k)| ErrorDef {
                name: n.to_string(),
                msg: m.to_string(),
                kind: *k,
            })
            .collect();
        for e in &schema.errors {
            if errors.iter().any(|x| x.name == e.id) {
                continue;
            }
            errors.push(ErrorDef {
                name: e.id.clone(),
                msg: e.signature.clone(),
                kind: ErrorKind::Declared,
            });
        }
        let declared: Vec<String> = schema.errors.iter().map(|e| e.id.clone()).collect();

        for action in &schema.actions {
            let ap = plan_action(&plan, schema, action, net_id, element_refs, &declared)
                .map_err(|e| format!("action {}: {e}", action.id))?;
            plan.actions.push(ap);
        }

        plan_surface(&mut plan, schema)?;

        // Kinds: what each raised error means. One error may not mean two
        // things (an access failure and a false clause).
        let mut set_kind = |name: &str, kind: ErrorKind, msg: &str| -> Result<(), String> {
            match errors.iter_mut().find(|e| e.name == name) {
                Some(e) if e.kind == ErrorKind::Declared => {
                    e.kind = kind;
                    Ok(())
                }
                Some(e) if e.kind == kind => Ok(()),
                Some(e) => Err(format!(
                    "error {name} would mean both {} and {}",
                    e.kind.as_str(),
                    kind.as_str()
                )),
                None => {
                    errors.push(ErrorDef {
                        name: name.to_string(),
                        msg: msg.to_string(),
                        kind,
                    });
                    Ok(())
                }
            }
        };
        for a in &plan.actions {
            if let Some(acc) = &a.access {
                set_kind(
                    &acc.error,
                    ErrorKind::Unauthorized,
                    "caller is not authorized",
                )?;
            }
            for c in &a.clauses {
                let msg = if c.src.len() > 80 {
                    format!("guard of {} failed", a.id)
                } else {
                    c.src.clone()
                };
                set_kind(&c.error, ErrorKind::GuardFalse, &msg)?;
            }
        }
        for v in &plan.views {
            if let Some((src, _, e)) = &v.require {
                set_kind(e, ErrorKind::GuardFalse, src)?;
            }
        }
        plan.errors = errors;

        let reserved = ["initialize"];
        for a in &plan.actions {
            if reserved.contains(&a.fn_name.as_str()) {
                return Err(format!("action name {} is reserved", a.id));
            }
        }
        for s in &plan.states {
            if ["event_sequence", "bump"].contains(&s.field.as_str()) {
                return Err(format!("state name {} is reserved", s.id));
            }
        }
        Ok(plan)
    }
}

/// The program's crate name: the net's name (`pflow/ERC20` -> `pflow_erc20`).
pub fn crate_name(net_id: &str, schema_name: &str) -> String {
    let base = if net_id.starts_with("pflow/") {
        net_id
    } else {
        schema_name
    };
    snake(base)
        .to_lowercase()
        .replace(['/', '-'], "_")
        .trim_start_matches("r#")
        .to_string()
}

/// A legacy net's value-less arcs, made explicit: `to` into an address
/// place, `isApproved` into a bool place (output arcs), the weight into a
/// numeric place when the arc declares one, `amount` into any other numeric
/// place. pflow-rs PR B's `firing::arc_value_name` reads `to` and
/// `isApproved` the same way; the canonical standards name every value.
pub fn normalize(schema: &Schema) -> Schema {
    let mut s = schema.clone();
    let structs: Vec<String> = s.types.iter().map(|t| t.name.clone()).collect();
    let leaf = |id: &str| -> Option<Ty> {
        let st = schema.state_by_id(id)?;
        if st.is_token() {
            return None;
        }
        StateTy::parse_data(&st.typ, &structs)
            .ok()
            .map(|t| t.value_ty())
    };
    for arc in &mut s.arcs {
        if !arc.value.is_empty() {
            continue;
        }
        let output = schema.state_by_id(&arc.target).is_some();
        let place = if output { &arc.target } else { &arc.source };
        let Some(t) = leaf(place) else { continue };
        arc.value = match t {
            Ty::U64 if arc.weight > 0 => arc.weight.to_string(),
            Ty::U64 => "amount".into(),
            Ty::Pubkey if output => "to".into(),
            Ty::Bool if output => "isApproved".into(),
            _ => continue,
        };
    }
    s
}

fn init_val(
    v: &serde_json::Value,
    t: Ty,
    genesis_idx: &dyn Fn(&str) -> Option<usize>,
    genesis: &[Param],
) -> Result<InitVal, String> {
    use serde_json::Value;
    if let Value::String(s) = v {
        if let Some(name) = s.strip_prefix('$') {
            let g =
                genesis_idx(name).ok_or_else(|| format!("${name} is not a genesis parameter"))?;
            if genesis[g].ty != t {
                return Err(format!("${name} is {}, used as {t}", genesis[g].ty));
            }
            return Ok(InitVal::Genesis(g));
        }
    }
    let lit = match (t, v) {
        (Ty::U64, Value::Number(n)) => Lit::Int(
            n.as_i64()
                .filter(|n| *n >= 0)
                .ok_or("not a non-negative int64")?,
        ),
        (Ty::U64, Value::String(s)) => {
            Lit::Int(s.parse().map_err(|_| format!("{s:?} is not an integer"))?)
        }
        (Ty::Bool, Value::Bool(b)) => Lit::Bool(*b),
        (Ty::Bytes32, Value::String(s)) => {
            Lit::Bytes32(parse_bytes32(s).ok_or_else(|| format!("{s:?} is not a bytes32"))?)
        }
        (Ty::Pubkey, Value::String(s)) if s.trim_start_matches("0x").chars().all(|c| c == '0') => {
            Lit::ZeroAddress
        }
        _ => {
            return Err(format!(
                "{v} cannot be a {t} literal on Solana (addresses come from genesis parameters)"
            ))
        }
    };
    Ok(InitVal::Lit(lit))
}

fn flatten_initial(
    v: &serde_json::Value,
    keys: &[Ty],
    value: Ty,
    prefix: &mut Vec<InitVal>,
    out: &mut Vec<(Vec<InitVal>, InitVal)>,
    genesis_idx: &dyn Fn(&str) -> Option<usize>,
    genesis: &[Param],
) -> Result<(), String> {
    if prefix.len() == keys.len() {
        out.push((prefix.clone(), init_val(v, value, genesis_idx, genesis)?));
        return Ok(());
    }
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{v} is not an object"))?;
    for (k, e) in obj {
        let kv = init_val(
            &serde_json::Value::String(k.clone()),
            keys[prefix.len()],
            genesis_idx,
            genesis,
        )?;
        prefix.push(kv);
        flatten_initial(e, keys, value, prefix, out, genesis_idx, genesis)?;
        prefix.pop();
    }
    Ok(())
}

fn const_value(v: &str) -> Option<Lit> {
    match v.trim() {
        "true" => Some(Lit::Bool(true)),
        "false" => Some(Lit::Bool(false)),
        t if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) => {
            t.parse::<i64>().ok().map(Lit::Int)
        }
        _ => None,
    }
}

fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_builtin(name: &str) -> bool {
    matches!(name, "caller" | "true" | "false")
}

/// go-pflow's `inferParamType` name table, extended with the standards'
/// names: the fallback when neither an arc nor the guard says what a name
/// is.
fn fallback_ty(name: &str) -> Ty {
    match name {
        "from" | "to" | "owner" | "spender" | "operator" | "receiver" | "beneficiary"
        | "caller" | "account" | "user" | "newOwner" | "shareOwner" | "moved"
        | "callerConfirmation" => Ty::Pubkey,
        "approved" | "revocable" | "isApproved" | "lock" => Ty::Bool,
        "role" => Ty::Bytes32,
        _ => Ty::U64,
    }
}

struct Builder<'a> {
    plan: &'a Plan,
    bindings: &'a HashMap<String, Ty>,
    types: HashMap<String, Ty>,
    seen: Vec<String>,
}

impl<'a> Builder<'a> {
    fn is_free(&self, name: &str) -> bool {
        !is_builtin(name) && self.plan.state(name).is_none() && !self.bindings.contains_key(name)
    }

    fn note_param(&mut self, name: &str) {
        if self.is_free(name) && !self.seen.iter().any(|s| s == name) {
            self.seen.push(name.to_string());
        }
    }

    fn set_ty(&mut self, name: &str, ty: Ty) -> Result<(), String> {
        if !is_ident(name) {
            return Err(format!("{name:?} is not a valid argument name"));
        }
        if name == "caller" {
            return if ty == Ty::Pubkey {
                Ok(())
            } else {
                Err(format!("caller is a Pubkey, used as {ty}"))
            };
        }
        if let Some(t) = self.bindings.get(name) {
            return if *t == ty {
                Ok(())
            } else {
                Err(format!("binding {name} is {t}, used as {ty}"))
            };
        }
        self.note_param(name);
        match self.types.get(name) {
            Some(t) if *t != ty => Err(format!("{name} is used as both {t} and {ty}")),
            _ => {
                self.types.insert(name.to_string(), ty);
                Ok(())
            }
        }
    }

    fn is_param_ident<'e>(&self, e: &'e Expr) -> Option<&'e str> {
        match e {
            Expr::Ident(n) if self.is_free(n) => Some(n),
            _ => None,
        }
    }

    fn ident_ty(&mut self, n: &str) -> Result<Option<Ty>, String> {
        if n == "caller" {
            return Ok(Some(Ty::Pubkey));
        }
        if n == "true" || n == "false" {
            return Ok(Some(Ty::Bool));
        }
        if let Some(t) = self.bindings.get(n) {
            return Ok(Some(*t));
        }
        if let Some(si) = self.plan.state(n) {
            return match &self.plan.states[si].ty {
                StateTy::Map { .. } => Err(format!("map state {n} used without a key")),
                t => Ok(Some(t.value_ty())),
            };
        }
        self.note_param(n);
        Ok(self.types.get(n).copied())
    }

    /// One inference pass over a guard; returns the expression's type when
    /// known. Run to a fixpoint by the caller.
    fn infer(&mut self, e: &Expr) -> Result<Option<Ty>, String> {
        Ok(match e {
            Expr::Ident(n) => self.ident_ty(n)?,
            Expr::Int(_) => Some(Ty::U64),
            Expr::Bool(_) => Some(Ty::Bool),
            Expr::Str(s) if parse_bytes32(s).is_some() => Some(Ty::Bytes32),
            Expr::Str(s) => return Err(format!("string literal {s:?} is not a bytes32")),
            Expr::Call(f, args) => match (f.as_str(), args.as_slice()) {
                ("address", [Expr::Int(0)]) => Some(Ty::Pubkey),
                ("tokens", [Expr::Str(_)]) => Some(Ty::U64),
                ("len", [a]) => {
                    if let Some(n) = self.is_param_ident(a) {
                        self.set_ty(n, Ty::VecU64)?;
                    } else {
                        return Err(format!("len({a}): only an array argument has a length"));
                    }
                    Some(Ty::U64)
                }
                _ => return Err(format!("call {e} is not translated")),
            },
            Expr::Not(inner) => {
                if let Some(n) = self.is_param_ident(inner) {
                    self.set_ty(n, Ty::Bool)?;
                }
                self.infer(inner)?;
                Some(Ty::Bool)
            }
            Expr::Field(obj, field) => match self.infer(obj)? {
                Some(Ty::Struct(si)) => {
                    let s = &self.plan.structs[si];
                    let f =
                        s.fields.iter().find(|f| &f.name == field).ok_or_else(|| {
                            format!("{e}: struct {} has no field {field}", s.name)
                        })?;
                    Some(f.ty)
                }
                Some(t) => return Err(format!("{e}: {t} has no fields")),
                None => None,
            },
            Expr::Index(..) => {
                let (root, keys) = e
                    .index_chain()
                    .ok_or_else(|| format!("index {e} must be state[key]..."))?;
                let si = self
                    .plan
                    .state(root)
                    .ok_or_else(|| format!("{root} is not a state"))?;
                let StateTy::Map { keys: kt, value } = self.plan.states[si].ty.clone() else {
                    return Err(format!("{root} is not a map"));
                };
                if keys.len() != kt.len() {
                    return Err(format!(
                        "{e}: {root} takes {} keys, got {} (partial reads are not translated)",
                        kt.len(),
                        keys.len()
                    ));
                }
                for (k, t) in keys.iter().zip(kt) {
                    if let Some(n) = self.is_param_ident(k) {
                        self.set_ty(n, t)?;
                    } else {
                        self.infer(k)?;
                    }
                }
                Some(value)
            }
            Expr::Bin(op, l, r) => {
                let lt = self.infer(l)?;
                let rt = self.infer(r)?;
                if op.is_comparison() {
                    if let (Some(n), Some(t)) = (self.is_param_ident(l), rt) {
                        self.set_ty(n, t)?;
                    }
                    if let (Some(n), Some(t)) = (self.is_param_ident(r), lt) {
                        self.set_ty(n, t)?;
                    }
                    Some(Ty::Bool)
                } else if op.is_arith() {
                    for side in [l, r] {
                        if let Some(n) = self.is_param_ident(side) {
                            self.set_ty(n, Ty::U64)?;
                        }
                    }
                    Some(Ty::U64)
                } else {
                    for side in [l, r] {
                        if let Some(n) = self.is_param_ident(side) {
                            self.set_ty(n, Ty::Bool)?;
                        }
                    }
                    Some(Ty::Bool)
                }
            }
        })
    }
}

/// The selectors of the EIP receiver hooks.
fn hook_selector(method: &str) -> Option<[u8; 4]> {
    Some(match method {
        "onERC721Received" => [0x15, 0x0b, 0x7a, 0x02],
        "onERC1155Received" => [0xf2, 0x3a, 0x6e, 0x61],
        "onERC1155BatchReceived" => [0xbc, 0x19, 0x7c, 0x81],
        "onTransferReceived" => [0x88, 0xa7, 0xca, 0x5c],
        "onApprovalReceived" => [0x7b, 0x04, 0xa2, 0xd0],
        _ => return None,
    })
}

/// Reads a callback binding's `call`: `R.code.length == 0 || I(R).m(args)
/// == ...` (an EOA accepts) or `R.code.length > 0 && I(R).m(args) == ...`
/// (it must be a contract). Returns (receiver, eoa_accepts, method, args).
fn parse_callback(call: &str) -> Result<(String, bool, String, Vec<String>), String> {
    let bad = || format!("callback {call:?}: want `R.code.length == 0 || I(R).hook(..) == ..`");
    let (recv, rest) = call.split_once(".code.length").ok_or_else(bad)?;
    let rest = rest.trim();
    let eoa_accepts = if rest.starts_with("== 0 ||") {
        true
    } else if rest.starts_with("> 0 &&") {
        false
    } else {
        return Err(bad());
    };
    let open = rest.find("(").ok_or_else(bad)?;
    let close = rest[open..].find(')').ok_or_else(bad)? + open;
    let recv2 = rest[open + 1..close].trim();
    if recv2 != recv.trim() {
        return Err(bad());
    }
    let after = &rest[close + 1..];
    let after = after.strip_prefix('.').ok_or_else(bad)?;
    let m_end = after.find('(').ok_or_else(bad)?;
    let method = after[..m_end].to_string();
    // The argument list, up to the matching parenthesis (`address(0)` nests).
    let mut depth = 0usize;
    let mut args_end = None;
    for (i, c) in after[m_end..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    args_end = Some(m_end + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let args_end = args_end.ok_or_else(bad)?;
    let mut args: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut d = 0usize;
    for c in after[m_end + 1..args_end].chars() {
        match c {
            '(' => {
                d += 1;
                cur.push(c)
            }
            ')' => {
                d -= 1;
                cur.push(c)
            }
            ',' if d == 0 => {
                args.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_string());
    }
    Ok((recv.trim().to_string(), eoa_accepts, method, args))
}

fn plan_action(
    plan: &Plan,
    schema: &Schema,
    action: &pflow_tokenmodel::Action,
    net_id: &str,
    element_refs: &BTreeMap<String, Vec<String>>,
    declared_errors: &[String],
) -> Result<ActionPlan, String> {
    let struct_names = plan.struct_names();
    let acl_err = |e: acl::AclError| e.to_string();
    let access_node = acl::access_guard(schema, action).map_err(acl_err)?;
    let guard_node = acl::action_guard(schema, action).map_err(acl_err)?;
    let lower = |n: &Node| expr::lower(n).map_err(|e| format!("guard {n}: {e}"));
    let access_expr = access_node.as_ref().map(lower).transpose()?;
    let guard_expr = guard_node.as_ref().map(lower).transpose()?;

    // Declared bindings: typed by their declaration, never arguments.
    let mut btypes: HashMap<String, Ty> = HashMap::new();
    for b in &action.bindings {
        if plan.state(&b.name).is_some() {
            return Err(format!("binding {} has the name of a state", b.name));
        }
        let ty =
            Ty::parse(&b.typ, &struct_names).map_err(|e| format!("binding {}: {e}", b.name))?;
        if btypes.insert(b.name.clone(), ty).is_some() {
            return Err(format!("binding {} declared twice", b.name));
        }
    }

    let inputs: Vec<_> = schema.input_arcs(&action.id);
    let outputs: Vec<_> = schema.output_arcs(&action.id);

    // ---- 1. argument names and types ----
    let mut b = Builder {
        plan,
        bindings: &btypes,
        types: HashMap::new(),
        seen: Vec::new(),
    };
    for (arc, state_id, _is_output) in inputs
        .iter()
        .map(|a| (*a, &a.source, false))
        .chain(outputs.iter().map(|a| (*a, &a.target, true)))
    {
        let si = plan
            .state(state_id)
            .ok_or_else(|| format!("arc touches unknown state {state_id}"))?;
        let value_ty = match &plan.states[si].ty {
            StateTy::Token => {
                if !arc.keys.is_empty() || !arc.value.is_empty() {
                    return Err(format!(
                        "token state {state_id}: arcs carry no keys or value"
                    ));
                }
                continue;
            }
            StateTy::Scalar(t) => {
                if !arc.keys.is_empty() {
                    return Err(format!("scalar state {state_id} takes no keys"));
                }
                if arc.batch {
                    return Err(format!("a batch arc on scalar {state_id}"));
                }
                *t
            }
            StateTy::Map { keys, value } => {
                if arc.keys.len() != keys.len() {
                    return Err(format!(
                        "arc on {state_id} has {} keys, the map takes {}",
                        arc.keys.len(),
                        keys.len()
                    ));
                }
                for (k, t) in arc.keys.iter().zip(keys) {
                    let t = if arc.batch && k.ends_with('s') && k != "caller" {
                        if *t != Ty::U64 {
                            return Err(format!("batch key {k}: only integer keys batch"));
                        }
                        Ty::VecU64
                    } else {
                        *t
                    };
                    b.set_ty(k, t)?;
                }
                *value
            }
        };
        let v = arc.value.trim();
        if v.is_empty() || v == "caller" {
            continue;
        }
        if let Some(lit) = const_value(v) {
            if lit.ty() != value_ty {
                return Err(format!("arc value {v} on {state_id} is not a {value_ty}"));
            }
            continue;
        }
        if btypes.contains_key(v) {
            return Err(format!("arc value {v} is a declared binding"));
        }
        let t = if arc.batch {
            if value_ty != Ty::U64 {
                return Err(format!("batch arc on {state_id}: only integers batch"));
            }
            Ty::VecU64
        } else {
            value_ty
        };
        b.set_ty(v, t)?;
    }
    for g in access_expr.iter().chain(guard_expr.iter()) {
        for _ in 0..4 {
            b.infer(g)?;
        }
    }
    // Names the declared bindings' calls use (`maxWithdraw(shareOwner)`).
    for d in &action.bindings {
        if let BindingSource::Callback = d.source {
            let (recv, _, _, args) = parse_callback(&d.call)?;
            b.set_ty(&recv, Ty::Pubkey)?;
            for a in args {
                if a == "data" || a == "\"\"" || a == "caller" || a == "address(0)" {
                    continue;
                }
                // An argument the action does not have (`from` in a mint's
                // `onERC1155Received(caller, from, ..)`) is the zero address.
            }
        }
    }
    for n in &b.seen {
        if plan.state(n).is_some() {
            return Err(format!("argument {n} has the name of a state"));
        }
    }
    let mut names = b.seen.clone();
    names.sort_by_key(|n| {
        (
            PARAM_ORDER
                .iter()
                .position(|o| o == n)
                .unwrap_or(PARAM_ORDER.len()),
            n.clone(),
        )
    });
    let mut params: Vec<Param> = names
        .iter()
        .map(|n| Param {
            name: n.clone(),
            field: snake(n),
            ty: b.types.get(n).copied().unwrap_or_else(|| fallback_ty(n)),
            kind: ParamKind::Net,
        })
        .collect();
    // The hook's `data` and the verifier's `proof` travel as bytes.
    for d in &action.bindings {
        match d.source {
            BindingSource::Callback
                if d.call.contains("data") && !params.iter().any(|p| p.name == "data") =>
            {
                params.push(Param {
                    name: "data".into(),
                    field: "data".into(),
                    ty: Ty::Bytes,
                    kind: ParamKind::CallbackData,
                })
            }
            BindingSource::Verifier => params.push(Param {
                name: "proof".into(),
                field: "proof".into(),
                ty: Ty::Bytes,
                kind: ParamKind::Proof,
            }),
            _ => {}
        }
    }
    let mut seen_fields = Vec::new();
    for p in &params {
        if seen_fields.contains(&p.field) {
            return Err(format!("two arguments are both {}", p.field));
        }
        seen_fields.push(p.field.clone());
    }

    let mut ap = ActionPlan {
        id: action.id.clone(),
        fn_name: snake(&action.id),
        camel: camel(&action.id),
        params,
        slots: Vec::new(),
        bindings: Vec::new(),
        access: None,
        guard: action.guard.clone(),
        clauses: Vec::new(),
        checks: Vec::new(),
        token_delta: Vec::new(),
        ops: Vec::new(),
        event: EventPlan::Legacy,
        emits: Vec::new(),
    };

    // ---- 2. arcs -> token checks and data ops (inputs, then outputs) ----
    let key_ref = |ap: &ActionPlan, k: &str| -> KeyRef {
        if k == "caller" {
            KeyRef::Caller
        } else {
            KeyRef::Param(ap.param(k).expect("arc key was recorded as a param"))
        }
    };
    let arc_val = |ap: &ActionPlan, arc: &pflow_tokenmodel::Arc, input: bool, ty: Ty| -> ArcVal {
        let v = arc.value.trim();
        if input && ty != Ty::U64 {
            return ArcVal::None;
        }
        if let Some(l) = const_value(v) {
            return ArcVal::Lit(l);
        }
        if v == "caller" {
            return ArcVal::Caller;
        }
        let p = ap.param(v).expect("arc value was recorded as a param");
        if ap.params[p].ty == Ty::VecU64 {
            ArcVal::Elem(p)
        } else {
            ArcVal::Param(p)
        }
    };
    let mut delta: BTreeMap<usize, i64> = BTreeMap::new();
    for (input, arcs) in [(true, &inputs), (false, &outputs)] {
        for arc in arcs.iter() {
            let id = if input { &arc.source } else { &arc.target };
            let si = plan.state(id).unwrap();
            let st = plan.states[si].clone();
            match &st.ty {
                StateTy::Token => {
                    let weight = arc.effective_weight();
                    if weight <= 0 {
                        return Err(format!("arc on {id}: weight must be positive"));
                    }
                    if input {
                        let kind = match arc.typ {
                            ArcType::Normal => TokenCheckKind::Consume,
                            ArcType::Read => TokenCheckKind::Read,
                            ArcType::Inhibitor => TokenCheckKind::Inhibit,
                        };
                        ap.checks.push(TokenCheck {
                            state: si,
                            weight: weight as u64,
                            kind,
                        });
                        if kind == TokenCheckKind::Consume {
                            *delta.entry(si).or_default() -= weight;
                        }
                    } else {
                        *delta.entry(si).or_default() += weight;
                    }
                }
                StateTy::Scalar(t) => {
                    if arc.typ != ArcType::Normal {
                        return Err(format!("read/inhibitor arc on data state {id}"));
                    }
                    let value = arc_val(&ap, arc, input, *t);
                    ap.ops.push(Op::Data {
                        input,
                        target: Target::Scalar(si),
                        value,
                    });
                }
                StateTy::Map { value: t, .. } => {
                    if arc.typ != ArcType::Normal {
                        return Err(format!("read/inhibitor arc on data state {id}"));
                    }
                    let value = arc_val(&ap, arc, input, *t);
                    let is_batch =
                        arc.batch
                            && (arc.keys.iter().any(|k| {
                                ap.param(k).is_some_and(|p| ap.params[p].ty == Ty::VecU64)
                            }) || matches!(value, ArcVal::Elem(_)));
                    if is_batch {
                        let mut arrays = Vec::new();
                        let keys = arc
                            .keys
                            .iter()
                            .map(|k| match ap.param(k) {
                                Some(p) if ap.params[p].ty == Ty::VecU64 => {
                                    arrays.push(p);
                                    BatchKey::Elem(p)
                                }
                                _ => BatchKey::One(key_ref(&ap, k)),
                            })
                            .collect();
                        if let ArcVal::Elem(p) = value {
                            arrays.push(p);
                        }
                        ap.ops.push(Op::Batch {
                            input,
                            state: si,
                            keys,
                            value,
                            arrays,
                        });
                    } else {
                        let keys = arc.keys.iter().map(|k| key_ref(&ap, k)).collect();
                        let slot = slot_for(&mut ap, plan, si, keys);
                        ap.ops.push(Op::Data {
                            input,
                            target: Target::Slot(slot),
                            value,
                        });
                    }
                }
            }
        }
    }
    ap.token_delta = delta.into_iter().filter(|(_, d)| *d != 0).collect();

    // ---- 3. declared bindings: how the program computes each ----
    for d in &action.bindings {
        let ty = btypes[&d.name];
        let source = plan_binding(&mut ap, plan, schema, action, d, &guard_node)
            .map_err(|e| format!("binding {}: {e}", d.name))?;
        ap.bindings.push(BindingPlan {
            name: d.name.clone(),
            field: format!("b_{}", snake(&d.name).trim_start_matches("r#")),
            ty,
            source,
            call: d.call.clone(),
        });
    }

    // ---- 4. access and guard clauses, resolved ----
    if let (Some(node), Some(e)) = (&access_node, &access_expr) {
        let expr = resolve(&mut ap, plan, e)?;
        if type_of(&ap, plan, &expr) != Ty::Bool {
            return Err(format!("access {} is not boolean", action.access));
        }
        let parsed = acl::parse_access(&action.access).map_err(acl_err)?;
        let modifier = parsed.modifier().unwrap_or("onlyOwner");
        let oz = if modifier == "onlyOwner" {
            "OwnableUnauthorizedAccount"
        } else {
            "AccessControlUnauthorizedAccount"
        };
        let error = if declared_errors.iter().any(|d| d == oz) {
            oz.to_string()
        } else {
            "PflowUnauthorized".to_string()
        };
        // OZ's arguments: the account, and for onlyRole the role it lacks.
        let mut args = vec![(RExpr::Caller, Ty::Pubkey)];
        if let acl::Access::OnlyRole(r) = &parsed {
            let role = acl::desugar(r, schema)
                .map_err(acl_err)
                .and_then(|n| expr::lower(&n))
                .and_then(|e| resolve(&mut ap, plan, &e))?;
            if type_of(&ap, plan, &role) == Ty::Bytes32 {
                args.push((role, Ty::Bytes32));
            }
        }
        ap.access = Some(AccessPlan {
            modifier,
            src: node.to_string(),
            expr,
            error,
            args,
        });
    }
    if let (Some(node), Some(g)) = (&guard_node, &guard_expr) {
        let srcs: Vec<String> = node.conjuncts().iter().map(|c| c.to_string()).collect();
        let clauses = g.clauses();
        if srcs.len() != clauses.len() {
            return Err("guard conjuncts do not line up".into());
        }
        for (n, (c, src)) in clauses.into_iter().zip(srcs).enumerate() {
            let expr = resolve(&mut ap, plan, c)?;
            if type_of(&ap, plan, &expr) != Ty::Bool {
                return Err(format!("guard clause {c} is not boolean"));
            }
            let key = format!("{net_id}#clause:{}/{}", action.id, n + 1);
            let mapped = action.errors.iter().find(|e| e.clause == n + 1);
            let error = mapped
                .map(|e| e.error.clone())
                .or_else(|| {
                    element_refs.get(&key).and_then(|iris| {
                        iris.iter().find_map(|iri| {
                            let frag = iri.split_once('#')?.1;
                            let name = frag.split('-').nth(1)?;
                            declared_errors.iter().find(|d| *d == name).cloned()
                        })
                    })
                })
                .unwrap_or_else(|| GUARD_FALSE.to_string());
            let args = if error == GUARD_FALSE {
                vec![(RExpr::Lit(Lit::Int(n as i64 + 1)), Ty::U64)]
            } else {
                error_args(&mut ap, plan, schema, mapped.map(|e| e.args.as_slice()))?
            };
            let deferred = reads_callback(&ap, &expr);
            ap.clauses.push(Clause {
                src,
                expr,
                error,
                args,
                deferred,
            });
        }
    }

    // ---- 5. the event ----
    // A canonical standard emits its declared events; a local net (whose
    // event declarations may leave parameters unbound) one per transition.
    if !schema.events.is_empty() && net_id.starts_with("pflow/") {
        if !action.event_id.is_empty() {
            let ev = schema
                .event_by_id(&action.event_id)
                .ok_or_else(|| format!("event {} is not declared", action.event_id))?;
            let binds = action.event_bindings.clone().unwrap_or_default();
            let mut fields = Vec::new();
            for p in &ev.parameters {
                let ty = Ty::parse(&p.typ, &struct_names)
                    .map_err(|e| format!("event {}.{}: {e}", ev.id, p.name))?;
                let src = binds
                    .get(&p.name)
                    .ok_or_else(|| format!("event {}: no binding for {}", ev.id, p.name))?;
                let node = pflow_tokenmodel::guard::compile(src)
                    .map_err(|e| format!("event binding {src}: {e}"))?
                    .ok_or_else(|| format!("event binding for {} is empty", p.name))?;
                let node = acl::desugar(&node, schema).map_err(acl_err)?;
                let e = expr::lower(&node)?;
                let r = resolve(&mut ap, plan, &e)?;
                let t = type_of(&ap, plan, &r);
                if t != ty {
                    return Err(format!(
                        "event {}.{} is {ty}, bound to {src} ({t})",
                        ev.id, p.name
                    ));
                }
                fields.push((p.name.clone(), snake(&p.name), ty, r));
            }
            ap.event = EventPlan::Declared {
                name: camel(&ev.id),
                fields,
            };
        } else {
            ap.event = EventPlan::Declared {
                name: String::new(),
                fields: Vec::new(),
            };
        }
        for em in &action.emits {
            let ev = schema
                .event_by_id(&em.event)
                .ok_or_else(|| format!("emits: event {} is not declared", em.event))?;
            let mut fields = Vec::new();
            for p in &ev.parameters {
                let ty = Ty::parse(&p.typ, &struct_names)
                    .map_err(|e| format!("event {}.{}: {e}", ev.id, p.name))?;
                let src = em
                    .bindings
                    .get(&p.name)
                    .ok_or_else(|| format!("emits {}: no binding for {}", ev.id, p.name))?;
                let r = resolve_text(&mut ap, plan, schema, src)?;
                let t = type_of(&ap, plan, &r);
                if t != ty {
                    return Err(format!(
                        "emits {}.{} is {ty}, bound to {src} ({t})",
                        ev.id, p.name
                    ));
                }
                fields.push((p.name.clone(), snake(&p.name), ty, r));
            }
            let when = if em.when.trim().is_empty() {
                None
            } else {
                let r = resolve_text(&mut ap, plan, schema, &em.when)?;
                if type_of(&ap, plan, &r) != Ty::Bool {
                    return Err(format!("emits {}: when {} is not boolean", ev.id, em.when));
                }
                Some(r)
            };
            ap.emits.push(EmitPlan {
                name: camel(&ev.id),
                fields,
                when,
            });
        }
    } else if !action.emits.is_empty() {
        return Err("emits on a net without declared events".into());
    }
    Ok(ap)
}

/// A guard expression's text (an event binding, a condition, a view's
/// requirement), resolved against `ap`.
pub fn resolve_text(
    ap: &mut ActionPlan,
    plan: &Plan,
    schema: &Schema,
    src: &str,
) -> Result<RExpr, String> {
    let node = pflow_tokenmodel::guard::compile(src)
        .map_err(|e| format!("{src}: {e}"))?
        .ok_or_else(|| format!("{src:?} is empty"))?;
    let node = acl::desugar(&node, schema).map_err(|e| e.to_string())?;
    let e = expr::lower(&node)?;
    resolve(ap, plan, &e)
}

/// A custom error's arguments (guard expressions over the input marking and
/// the bindings), resolved and typed, for the line the program logs.
fn error_args(
    ap: &mut ActionPlan,
    plan: &Plan,
    schema: &Schema,
    args: Option<&[String]>,
) -> Result<Vec<(RExpr, Ty)>, String> {
    let mut out = Vec::new();
    for a in args.unwrap_or_default() {
        let r =
            resolve_text(ap, plan, schema, a).map_err(|e| format!("error argument {a}: {e}"))?;
        let t = type_of(ap, plan, &r);
        if !matches!(t, Ty::U64 | Ty::Pubkey | Ty::Bool | Ty::Bytes32) {
            return Err(format!("error argument {a} is {t}, not a scalar"));
        }
        out.push((r, t));
    }
    Ok(out)
}

/// Whether `e` reads a receiver hook's answer (a `callback` binding).
fn reads_callback(ap: &ActionPlan, e: &RExpr) -> bool {
    match e {
        RExpr::Binding(b) => matches!(ap.bindings[*b].source, BindingSrc::Callback(_)),
        RExpr::Bin { l, r, .. } => reads_callback(ap, l) || reads_callback(ap, r),
        RExpr::Not(x) => reads_callback(ap, x),
        RExpr::Field { obj, .. } => reads_callback(ap, obj),
        _ => false,
    }
}

/// A bare action with only parameters: the context a view's requirement or
/// a genesis event resolves in.
fn bare_action(id: &str, params: Vec<Param>) -> ActionPlan {
    ActionPlan {
        id: id.to_string(),
        fn_name: snake(id),
        camel: camel(id),
        params,
        slots: Vec::new(),
        bindings: Vec::new(),
        access: None,
        guard: String::new(),
        clauses: Vec::new(),
        checks: Vec::new(),
        token_delta: Vec::new(),
        ops: Vec::new(),
        event: EventPlan::Legacy,
        emits: Vec::new(),
    }
}

/// The views, interfaces, genesis events and metadata of a canonical
/// standard (v2.1).
fn plan_surface(plan: &mut Plan, schema: &Schema) -> Result<(), String> {
    let struct_names = plan.struct_names();
    let genesis_idx = |plan: &Plan, n: &str| -> Result<usize, String> {
        plan.genesis
            .iter()
            .position(|g| g.name == n)
            .ok_or_else(|| format!("${n} is not a genesis parameter"))
    };
    let mut meta: Vec<usize> = (0..plan.genesis.len())
        .filter(|g| plan.genesis[*g].ty == Ty::Str)
        .collect();
    for v in &schema.views {
        let mut params = Vec::new();
        for p in &v.params {
            let ty =
                Ty::parse(&p.typ, &struct_names).map_err(|e| format!("view {}: {e}", v.name))?;
            if !ty.is_key() {
                return Err(format!("view {}: parameter {} is {ty}", v.name, p.name));
            }
            params.push(Param {
                name: p.name.clone(),
                field: snake(&p.name),
                ty,
                kind: ParamKind::Net,
            });
        }
        let mut ap = bare_action(&v.name, params);
        let text = v.value.trim();
        let value = if let Some(g) = text.strip_prefix('$') {
            ViewValue::Genesis(genesis_idx(plan, g)?)
        } else if let Some(inner) = text
            .strip_prefix("concat(")
            .and_then(|r| r.strip_suffix(')'))
        {
            let (a, b) = inner
                .split_once(',')
                .ok_or_else(|| format!("view {}: {text} is not concat(base, id)", v.name))?;
            let base = genesis_idx(plan, a.trim().trim_start_matches('$'))?;
            let param = ap
                .param(b.trim())
                .ok_or_else(|| format!("view {}: {} is not a parameter", v.name, b.trim()))?;
            if plan.genesis[base].ty != Ty::Str || ap.params[param].ty != Ty::U64 {
                return Err(format!(
                    "view {}: concat takes a string base and an integer id",
                    v.name
                ));
            }
            ViewValue::ConcatId { base, param }
        } else {
            return Err(format!("view {}: value {text} is not translated", v.name));
        };
        let g = match value {
            ViewValue::Genesis(g) | ViewValue::ConcatId { base: g, .. } => g,
        };
        let want = match v.returns.as_str() {
            "string" => Ty::Str,
            "bool" => Ty::Bool,
            "address" => Ty::Pubkey,
            r if r.starts_with("uint") => Ty::U64,
            r => return Err(format!("view {}: returns {r} is not translated", v.name)),
        };
        if want == Ty::Pubkey || plan.genesis[g].ty != want {
            return Err(format!(
                "view {}: returns {}, the value is {}",
                v.name, v.returns, plan.genesis[g].ty
            ));
        }
        if !meta.contains(&g) {
            meta.push(g);
        }
        let require = if v.require.trim().is_empty() {
            None
        } else {
            let r = resolve_text(&mut ap, plan, schema, &v.require)?;
            if type_of(&ap, plan, &r) != Ty::Bool {
                return Err(format!("view {}: require is not boolean", v.name));
            }
            let e = v
                .error
                .as_ref()
                .map(|e| e.error.clone())
                .unwrap_or_else(|| GUARD_FALSE.to_string());
            Some((v.require.clone(), r, e))
        };
        let require_args = match (&require, &v.error) {
            (None, _) => Vec::new(),
            (Some(_), None) => vec![(RExpr::Lit(Lit::Int(1)), Ty::U64)],
            (Some(_), Some(e)) => error_args(&mut ap, plan, schema, Some(e.args.as_slice()))?,
        };
        plan.views.push(ViewPlan {
            name: v.name.clone(),
            ap,
            returns: v.returns.clone(),
            value,
            require,
            require_args,
        });
    }
    meta.sort();
    plan.meta = meta;

    for i in &schema.interfaces {
        let h = i.id.trim_start_matches("0x");
        let n = u32::from_str_radix(h, 16)
            .ok()
            .filter(|_| h.len() == 8)
            .ok_or_else(|| format!("interface {}: id {} is not 4 bytes", i.name, i.id))?;
        plan.interfaces.push((i.name.clone(), n.to_be_bytes()));
    }

    for em in &schema.genesis_events {
        if !em.when.trim().is_empty() {
            return Err(format!(
                "genesis event {}: a condition is not translated",
                em.event
            ));
        }
        let ev = schema
            .event_by_id(&em.event)
            .ok_or_else(|| format!("genesis event {} is not declared", em.event))?;
        let mut ap = bare_action("genesis", Vec::new());
        let mut fields = Vec::new();
        for p in &ev.parameters {
            let ty = Ty::parse(&p.typ, &struct_names)
                .map_err(|e| format!("event {}.{}: {e}", ev.id, p.name))?;
            let src = em
                .bindings
                .get(&p.name)
                .ok_or_else(|| format!("genesis event {}: no binding for {}", ev.id, p.name))?;
            let RExpr::Lit(l) = resolve_text(&mut ap, plan, schema, src)? else {
                return Err(format!(
                    "genesis event {}.{}: {src} is not a literal",
                    ev.id, p.name
                ));
            };
            if l.ty() != ty {
                return Err(format!(
                    "genesis event {}.{} is {ty}, bound to {src}",
                    ev.id, p.name
                ));
            }
            fields.push((p.name.clone(), snake(&p.name), ty, l));
        }
        plan.genesis_events.push(GenesisEvent {
            name: camel(&ev.id),
            fields,
        });
    }

    // Every declared event: the standard's own, in its order (one no
    // transition emits, as AccessControl's RoleAdminChanged without a
    // granted role, is still declared, as OZ's interface declares it), then
    // any other the program emits.
    let mut events: Vec<EventDef> = Vec::new();
    let declared: &[pflow_tokenmodel::schema::Event] = if plan.net_id.starts_with("pflow/") {
        &schema.events
    } else {
        &[]
    };
    for ev in declared {
        let mut fields = Vec::new();
        for p in &ev.parameters {
            let ty = Ty::parse(&p.typ, &struct_names)
                .map_err(|e| format!("event {}.{}: {e}", ev.id, p.name))?;
            fields.push((p.name.clone(), snake(&p.name), ty));
        }
        events.push(EventDef {
            name: camel(&ev.id),
            fields,
        });
    }
    let mut add = |name: &str, fields: Vec<(String, String, Ty)>| {
        if !name.is_empty() && !events.iter().any(|e| e.name == name) {
            events.push(EventDef {
                name: name.to_string(),
                fields,
            });
        }
    };
    for a in &plan.actions {
        if let EventPlan::Declared { name, fields } = &a.event {
            add(
                name,
                fields
                    .iter()
                    .map(|(n, f, t, _)| (n.clone(), f.clone(), *t))
                    .collect(),
            );
        }
        for e in &a.emits {
            add(
                &e.name,
                e.fields
                    .iter()
                    .map(|(n, f, t, _)| (n.clone(), f.clone(), *t))
                    .collect(),
            );
        }
    }
    for e in &plan.genesis_events {
        add(
            &e.name,
            e.fields
                .iter()
                .map(|(n, f, t, _)| (n.clone(), f.clone(), *t))
                .collect(),
        );
    }
    plan.events = events;
    Ok(())
}

/// How a declared binding is computed on chain.
fn plan_binding(
    ap: &mut ActionPlan,
    plan: &Plan,
    schema: &Schema,
    action: &pflow_tokenmodel::Action,
    d: &pflow_tokenmodel::schema::Binding,
    guard: &Option<Node>,
) -> Result<BindingSrc, String> {
    let param = |ap: &ActionPlan, n: &str| -> Result<usize, String> {
        ap.param(n)
            .ok_or_else(|| format!("needs an argument {n} (call {:?})", d.call))
    };
    let arcs_in: Vec<_> = schema.input_arcs(&action.id);
    Ok(match d.source {
        BindingSource::Clock => {
            if d.typ != "uint256" && d.typ != "uint64" {
                return Err("a clock binding is an integer".into());
            }
            BindingSrc::Clock
        }
        BindingSource::Verifier => {
            if d.typ != "bool" {
                return Err("a verifier binding is a bool".into());
            }
            BindingSrc::Verifier {
                proof: param(ap, "proof")?,
            }
        }
        BindingSource::Signature => {
            if !d.call.contains("Permit(") {
                return Err(format!(
                    "signature {:?}: only ERC-2612 Permit is supported",
                    d.call
                ));
            }
            let owner = param(ap, "owner")?;
            let nonces = plan
                .state("nonces")
                .ok_or("ERC-2612 permit needs a nonces place")?;
            let nonce = slot_for(ap, plan, nonces, vec![KeyRef::Param(owner)]);
            BindingSrc::Signature(Permit {
                owner,
                spender: param(ap, "spender")?,
                value: param(ap, "value")?,
                deadline: param(ap, "deadline")?,
                nonce,
            })
        }
        BindingSource::Callback => {
            let (recv, eoa_accepts, method, args) = parse_callback(&d.call)?;
            let selector =
                hook_selector(&method).ok_or_else(|| format!("unknown receiver hook {method}"))?;
            let receiver = param(ap, &recv)?;
            let mut payload = Vec::new();
            let mut data = None;
            for a in args {
                match a.as_str() {
                    "caller" => payload.push(RExpr::Caller),
                    "address(0)" => payload.push(RExpr::Lit(Lit::ZeroAddress)),
                    "\"\"" => {}
                    "data" => data = Some(param(ap, "data")?),
                    n => payload.push(match ap.param(n) {
                        Some(p) => RExpr::Param(p),
                        None => RExpr::Lit(Lit::ZeroAddress),
                    }),
                }
            }
            BindingSrc::Callback(Callback {
                receiver,
                method,
                selector,
                eoa_accepts,
                payload,
                data,
                field: format!(
                    "receiver_{}",
                    ap.params[receiver].field.trim_start_matches("r#")
                ),
            })
        }
        BindingSource::View => {
            let call = d.call.trim();
            if let Some(rest) = call
                .strip_prefix("maxWithdraw(")
                .or_else(|| call.strip_prefix("maxRedeem("))
            {
                let owner = rest.trim_end_matches(')').trim();
                let owner_p = param(ap, owner)?;
                // The vault's places, read off the action's own arcs: the
                // share balance it burns from, and the share supply and the
                // assets it takes.
                let find = |keys: &[&str], value: &str| -> Result<usize, String> {
                    arcs_in
                        .iter()
                        .find(|a| {
                            a.value == value
                                && a.keys.iter().map(String::as_str).eq(keys.iter().copied())
                        })
                        .and_then(|a| plan.state(&a.source))
                        .ok_or_else(|| {
                            format!(
                                "cannot find the vault's place keyed {keys:?} with value {value}"
                            )
                        })
                };
                let bal_state = find(&[owner], "shares")?;
                let balance = slot_for(ap, plan, bal_state, vec![KeyRef::Param(owner_p)]);
                if call.starts_with("maxWithdraw") {
                    BindingSrc::View(View::MaxWithdraw {
                        balance,
                        assets: find(&[], "assets")?,
                        supply: find(&[], "shares")?,
                    })
                } else {
                    BindingSrc::View(View::MaxRedeem { balance })
                }
            } else if call.starts_with("vestedPayout(") {
                let token = param(ap, "tokenId")?;
                // The schedule map the guard reads, keyed by tokenId.
                let mut found = None;
                if let Some(g) = guard {
                    g.walk(&mut |n| {
                        if let Node::Index { object, .. } = n {
                            if let Node::Identifier(root) = object.as_ref() {
                                if let Some(si) = plan.state(root) {
                                    if let StateTy::Map {
                                        value: Ty::Struct(sti),
                                        ..
                                    } = plan.states[si].ty
                                    {
                                        let f: Vec<&str> = plan.structs[sti]
                                            .fields
                                            .iter()
                                            .map(|f| f.name.as_str())
                                            .collect();
                                        if ["total", "start", "end", "revokedAt"]
                                            .iter()
                                            .all(|x| f.contains(x))
                                        {
                                            found = Some(si);
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                let si = found.ok_or("the guard reads no vesting schedule map")?;
                let schedule = slot_for(ap, plan, si, vec![KeyRef::Param(token)]);
                BindingSrc::View(View::Vested { schedule })
            } else {
                return Err(format!("view {call:?} has no Solana computation"));
            }
        }
    })
}

pub fn slot_for(ap: &mut ActionPlan, plan: &Plan, state: usize, keys: Vec<KeyRef>) -> usize {
    if let Some(i) = ap
        .slots
        .iter()
        .position(|s| s.state == state && s.keys == keys)
    {
        return i;
    }
    let mut field = plan.states[state]
        .field
        .trim_start_matches("r#")
        .to_string();
    for k in &keys {
        field.push('_');
        match k {
            KeyRef::Caller => field.push_str("caller"),
            KeyRef::Param(p) => field.push_str(ap.params[*p].field.trim_start_matches("r#")),
            KeyRef::Slot(s) => field.push_str(&ap.slots[*s].field),
            KeyRef::Lit(Lit::ZeroAddress) => field.push_str("zero"),
            KeyRef::Lit(Lit::Int(n)) => field.push_str(&n.to_string()),
            KeyRef::Lit(Lit::Bool(b)) => field.push_str(&b.to_string()),
            KeyRef::Lit(Lit::Bytes32(b)) => {
                field.push('r');
                for x in &b[..4] {
                    field.push_str(&format!("{x:02x}"));
                }
            }
        }
    }
    // Keep account names short and unique.
    if field.len() > 60 {
        field = format!(
            "{}_{}",
            plan.states[state].field.trim_start_matches("r#"),
            ap.slots.len()
        );
    }
    while ap.slots.iter().any(|s| s.field == field) {
        field.push('_');
    }
    ap.slots.push(Slot { state, keys, field });
    ap.slots.len() - 1
}

/// The type of a resolved expression (already checked by [`resolve`]).
pub fn type_of(ap: &ActionPlan, plan: &Plan, e: &RExpr) -> Ty {
    match e {
        RExpr::Bin { op, operand, .. } => {
            if op.is_arith() {
                *operand
            } else {
                Ty::Bool
            }
        }
        RExpr::Not(_) => Ty::Bool,
        RExpr::Param(p) => ap.params[*p].ty,
        RExpr::Caller => Ty::Pubkey,
        RExpr::Marking(s) => plan.states[*s].ty.value_ty(),
        RExpr::Slot(s) => plan.states[ap.slots[*s].state].ty.value_ty(),
        RExpr::Lit(l) => l.ty(),
        RExpr::Field { struct_, field, .. } => plan.structs[*struct_].fields[*field].ty,
        RExpr::Len(_) => Ty::U64,
        RExpr::Binding(b) => ap.bindings[*b].ty,
    }
}

pub fn resolve(ap: &mut ActionPlan, plan: &Plan, e: &Expr) -> Result<RExpr, String> {
    Ok(match e {
        Expr::Ident(n) if n == "caller" => RExpr::Caller,
        Expr::Ident(n) if n == "true" => RExpr::Lit(Lit::Bool(true)),
        Expr::Ident(n) if n == "false" => RExpr::Lit(Lit::Bool(false)),
        Expr::Ident(n) => {
            if let Some(si) = plan.state(n) {
                if matches!(plan.states[si].ty, StateTy::Map { .. }) {
                    return Err(format!("map state {n} used without a key"));
                }
                RExpr::Marking(si)
            } else if let Some(b) = ap.binding(n) {
                RExpr::Binding(b)
            } else {
                RExpr::Param(ap.param(n).ok_or_else(|| format!("unknown name {n}"))?)
            }
        }
        Expr::Int(n) => {
            if *n < 0 || *n > i64::MAX as i128 {
                return Err(format!("literal {n} is outside int64"));
            }
            RExpr::Lit(Lit::Int(*n as i64))
        }
        Expr::Bool(b) => RExpr::Lit(Lit::Bool(*b)),
        Expr::Str(s) => match parse_bytes32(s) {
            Some(b) => RExpr::Lit(Lit::Bytes32(b)),
            None => return Err(format!("string literal {s:?} is not a bytes32")),
        },
        Expr::Call(f, args) => match (f.as_str(), args.as_slice()) {
            ("address", [Expr::Int(0)]) => RExpr::Lit(Lit::ZeroAddress),
            ("tokens", [Expr::Str(p)]) => {
                let si = plan
                    .state(p)
                    .filter(|si| plan.states[*si].ty == StateTy::Token)
                    .ok_or_else(|| format!("tokens({p:?}): not a token state"))?;
                RExpr::Marking(si)
            }
            ("len", [Expr::Ident(n)]) => {
                let p = ap
                    .param(n)
                    .ok_or_else(|| format!("len({n}): unknown argument"))?;
                if ap.params[p].ty != Ty::VecU64 {
                    return Err(format!("len({n}): not an array"));
                }
                RExpr::Len(p)
            }
            _ => return Err(format!("call {e} is not translated")),
        },
        Expr::Not(inner) => {
            let r = resolve(ap, plan, inner)?;
            if type_of(ap, plan, &r) != Ty::Bool {
                return Err(format!("!{inner}: operand is not boolean"));
            }
            RExpr::Not(Box::new(r))
        }
        Expr::Field(obj, name) => {
            let o = resolve(ap, plan, obj)?;
            let Ty::Struct(si) = type_of(ap, plan, &o) else {
                return Err(format!("{e}: not a struct"));
            };
            let fi = plan.structs[si]
                .fields
                .iter()
                .position(|f| &f.name == name)
                .ok_or_else(|| format!("{e}: no field {name}"))?;
            RExpr::Field {
                obj: Box::new(o),
                struct_: si,
                field: fi,
            }
        }
        Expr::Index(..) => {
            let (root, keys) = e
                .index_chain()
                .ok_or_else(|| format!("index {e} must be state[key]..."))?;
            let si = plan
                .state(root)
                .ok_or_else(|| format!("{root} is not a state"))?;
            let StateTy::Map { keys: kt, .. } = plan.states[si].ty.clone() else {
                return Err(format!("{root} is not a map"));
            };
            if keys.len() != kt.len() {
                return Err(format!("{e}: {root} takes {} keys", kt.len()));
            }
            let mut refs = Vec::new();
            for (k, t) in keys.into_iter().zip(kt) {
                let r = match k {
                    Expr::Ident(n) if n == "caller" => KeyRef::Caller,
                    Expr::Ident(n) if plan.state(n).is_none() && ap.binding(n).is_none() => {
                        KeyRef::Param(ap.param(n).ok_or_else(|| format!("unknown key {n}"))?)
                    }
                    Expr::Call(f, a) if f == "address" && a == &[Expr::Int(0)] => {
                        KeyRef::Lit(Lit::ZeroAddress)
                    }
                    Expr::Int(n) if *n >= 0 && *n <= i64::MAX as i128 => {
                        KeyRef::Lit(Lit::Int(*n as i64))
                    }
                    Expr::Str(s) if parse_bytes32(s).is_some() => {
                        KeyRef::Lit(Lit::Bytes32(parse_bytes32(s).unwrap()))
                    }
                    inner @ Expr::Index(..) => match resolve(ap, plan, inner)? {
                        RExpr::Slot(s) => KeyRef::Slot(s),
                        _ => unreachable!(),
                    },
                    other => return Err(format!("key {other} in {e} is not translated")),
                };
                let kty = match &r {
                    KeyRef::Caller => Ty::Pubkey,
                    KeyRef::Param(p) => ap.params[*p].ty,
                    KeyRef::Slot(s) => plan.states[ap.slots[*s].state].ty.value_ty(),
                    KeyRef::Lit(l) => l.ty(),
                };
                if kty != t {
                    return Err(format!("{e}: key {k} is {kty}, the map key is {t}"));
                }
                refs.push(r);
            }
            RExpr::Slot(slot_for(ap, plan, si, refs))
        }
        Expr::Bin(op, l, r) => {
            let lr = resolve(ap, plan, l)?;
            let rr = resolve(ap, plan, r)?;
            let lt = type_of(ap, plan, &lr);
            let rt = type_of(ap, plan, &rr);
            if lt != rt {
                return Err(format!("{e}: compares {lt} with {rt}"));
            }
            match op {
                BinOp::And | BinOp::Or if lt != Ty::Bool => {
                    return Err(format!("{e}: {} needs booleans", op.symbol()))
                }
                o if o.is_arith() && lt != Ty::U64 => {
                    return Err(format!("{e}: arithmetic needs integers"))
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge if lt != Ty::U64 => {
                    return Err(format!("{e}: ordering needs integers"))
                }
                BinOp::Eq | BinOp::Ne if matches!(lt, Ty::Struct(_) | Ty::VecU64 | Ty::Bytes) => {
                    return Err(format!("{e}: comparing {lt} values is not translated"))
                }
                _ => {}
            }
            RExpr::Bin {
                op: *op,
                l: Box::new(lr),
                r: Box::new(rr),
                operand: lt,
            }
        }
    })
}

/// Every slot an expression reads (including slots used as keys).
pub fn slots_in(ap: &ActionPlan, e: &RExpr, out: &mut Vec<usize>) {
    match e {
        RExpr::Slot(s) => {
            push_slot(ap, *s, out);
        }
        RExpr::Not(inner) => slots_in(ap, inner, out),
        RExpr::Field { obj, .. } => slots_in(ap, obj, out),
        RExpr::Bin { l, r, .. } => {
            slots_in(ap, l, out);
            slots_in(ap, r, out);
        }
        _ => {}
    }
}

fn push_slot(ap: &ActionPlan, s: usize, out: &mut Vec<usize>) {
    if !out.contains(&s) {
        out.push(s);
    }
    for k in &ap.slots[s].keys {
        if let KeyRef::Slot(x) = k {
            push_slot(ap, *x, out);
        }
    }
}
