mod cache;
mod handles;
mod schema;

pub(crate) use cache::*;
pub(crate) use handles::*;
pub(crate) use schema::*;

use crate::{BridgeError, Result};
use mc_mappings::{ClassId, ResolveError, Selection};

pub(super) fn signature_mismatch(symbol: &str, detail: impl Into<String>) -> BridgeError {
    BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source: ResolveError::InvalidData(detail.into()),
    }
}

pub(super) fn resolve_class_mapping<'a>(selection: Selection<'a>, symbol: &str) -> Result<&'a str> {
    let id = parse_class_id(symbol)?;
    selection
        .class(&id)
        .map(|c| c.runtime_name)
        .map_err(|source| BridgeError::Mapping {
            symbol: symbol.to_owned(),
            source,
        })
}

fn parse_class_id(symbol: &str) -> Result<ClassId> {
    symbol.parse().map_err(|e| BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source: ResolveError::InvalidData(format!("invalid class identifier: {e}")),
    })
}
