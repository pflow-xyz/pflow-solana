//! The nets this repository generates and verifies.
//!
//! First the canonical standards, `pflow_tokenmodel::standards::all()`
//! (`pflow/Ownable` ... `pflow/Combined`), the list every backend
//! implements identically. Then this repository's local nets: the ERC nets are pflow-tokenmodel's (`pflow_tokenmodel::erc`: go-pflow's
//! `examples/erc` and bitwrap-io's `erc/` templates), the same schemas pflow-solidity
//! generates from, so the two backends can be compared program for
//! contract. `coffeeshop` is this crate's own: the ERC nets have no token
//! states, and it exercises what they do not, weighted arcs, read arcs,
//! inhibitor arcs and constant-weight data arcs on one marking. `gate` is
//! pflow-cel's token-state net, taken from its conformance vectors, so the
//! vectors' firings of it run against a program too.

use std::collections::{BTreeMap, HashMap};

use pflow_tokenmodel::{erc, standards, Action, Arc, ArcType, Schema};

/// A net to generate: its id (`pflow/ERC20`, or a local net's name), its
/// schema, and the EIP / OpenZeppelin IRIs its standard keys by element id.
#[derive(Debug, Clone)]
pub struct Source {
    pub net_id: String,
    pub schema: Schema,
    pub element_refs: BTreeMap<String, Vec<String>>,
}

impl Source {
    pub fn is_standard(&self) -> bool {
        self.net_id.starts_with("pflow/")
    }
}

/// Every net: the canonical standards in list order, then the local nets.
pub fn all() -> Vec<Source> {
    let mut v: Vec<Source> = standards::all()
        .into_iter()
        .map(|s| Source {
            net_id: s.id.clone(),
            element_refs: s.element_refs.clone(),
            schema: s.schema,
        })
        .collect();
    v.extend(local().into_iter().map(|s| Source {
        net_id: s.name.clone(),
        schema: s,
        element_refs: BTreeMap::new(),
    }));
    v
}

/// This repository's own nets, by program name.
pub fn local() -> Vec<Schema> {
    vec![
        erc20(),
        erc721(),
        erc1155(),
        bitwrap_erc20(),
        bitwrap_erc721(),
        bitwrap_erc1155(),
        coffeeshop(),
        gate(),
    ]
}

pub fn by_name(name: &str) -> Option<Source> {
    all()
        .into_iter()
        .find(|s| s.net_id == name || crate::plan::crate_name(&s.net_id, &s.schema.name) == name)
}

/// ERC-20 fungible token (SPL-Token-shaped on Solana: u64 amounts).
pub fn erc20() -> Schema {
    erc::go_pflow::erc020("erc20")
}

/// ERC-721 non-fungible token.
pub fn erc721() -> Schema {
    erc::go_pflow::erc721("erc721")
}

/// ERC-1155 multi-token.
pub fn erc1155() -> Schema {
    erc::go_pflow::erc1155("erc1155")
}

/// bitwrap-io's ERC-20 template (`pflow_tokenmodel::erc::bitwrap`).
pub fn bitwrap_erc20() -> Schema {
    erc::bitwrap::erc020("bitwrap_erc20")
}

/// bitwrap-io's ERC-721 template.
pub fn bitwrap_erc721() -> Schema {
    erc::bitwrap::erc0721("bitwrap_erc721")
}

/// bitwrap-io's ERC-1155 template.
pub fn bitwrap_erc1155() -> Schema {
    erc::bitwrap::erc01155("bitwrap_erc1155")
}

fn action(id: &str, guard: &str) -> Action {
    Action {
        id: id.into(),
        guard: guard.into(),
        event_id: String::new(),
        event_bindings: None::<HashMap<String, String>>,
        ..Default::default()
    }
}

fn arc(source: &str, target: &str, weight: i64, typ: ArcType) -> Arc {
    Arc {
        source: source.into(),
        target: target.into(),
        weight,
        typ,
        ..Default::default()
    }
}

/// A coffee shop: beans are brewed two at a time into cups while the shop
/// is open (read arc), a cup is served to a customer for a price, the shop
/// can only close with no cups waiting (inhibitor arc), and is restocked
/// only while closed.
pub fn coffeeshop() -> Schema {
    use ArcType::{Inhibitor, Normal, Read};
    let mut s = Schema::new("coffeeshop");
    s.version = "coffeeshop:1.0.0".into();
    s.add_token_state("beans", 10)
        .add_token_state("cups", 0)
        .add_token_state("open", 1)
        .add_token_state("closed", 0)
        .add_data_state("served", "map[address]uint256", None, true)
        .add_data_state("revenue", "uint256", None, true);
    s.add_action(action("brew", ""))
        .add_action(action("serve", "to != address(0) && price >= 3"))
        .add_action(action("refund", "caller == to && served[to] >= 1"))
        .add_action(action("close", ""))
        .add_action(action("reopen", ""))
        .add_action(action("restock", ""));
    // brew: two beans make a cup, while open
    s.add_arc(arc("beans", "brew", 2, Normal))
        .add_arc(arc("open", "brew", 1, Read))
        .add_arc(arc("brew", "cups", 1, Normal));
    // serve: a cup to `to`, for `price`
    s.add_arc(arc("cups", "serve", 1, Normal))
        .add_arc(arc("open", "serve", 1, Read))
        .add_arc(Arc {
            source: "serve".into(),
            target: "served".into(),
            keys: vec!["to".into()],
            weight: 1,
            ..Default::default()
        })
        .add_arc(Arc {
            source: "serve".into(),
            target: "revenue".into(),
            value: "price".into(),
            ..Default::default()
        });
    // refund: the customer hands one back
    s.add_arc(Arc {
        source: "served".into(),
        target: "refund".into(),
        keys: vec!["to".into()],
        weight: 1,
        ..Default::default()
    })
    .add_arc(Arc {
        source: "revenue".into(),
        target: "refund".into(),
        value: "price".into(),
        ..Default::default()
    });
    // close: only with no cups waiting
    s.add_arc(arc("open", "close", 1, Normal))
        .add_arc(arc("cups", "close", 1, Inhibitor))
        .add_arc(arc("close", "closed", 1, Normal));
    // reopen
    s.add_arc(arc("closed", "reopen", 1, Normal))
        .add_arc(arc("reopen", "open", 1, Normal));
    // restock: five beans, only while closed
    s.add_arc(arc("closed", "restock", 1, Read))
        .add_arc(arc("restock", "beans", 5, Normal));
    s
}

/// pflow-cel's `Gate` net (`pflow-cel/Gate` in `testdata/conformance.json`):
/// weighted, read and inhibitor arcs on token states, and place
/// capacities, which the program enforces.
pub fn gate() -> Schema {
    let v = crate::conformance::vectors().expect("pinned conformance vectors");
    let mut s = crate::conformance::net_schema(&v, "pflow-cel/Gate").expect("pflow-cel/Gate");
    s.name = "gate".into();
    s
}
