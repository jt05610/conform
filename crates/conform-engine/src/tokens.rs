//! The tokens with several objects, as links in `object_object`: one from the first object to each other one, named
//! after the place and the variable. No object is in two tokens (proved), so the links give the tokens back.
use crate::store::{self, RelationRow};
use crate::EngineError;
use conform_core::contracts::{ExecutionState, Tokens};
use conform_proto::ir::{ActionIr, Ir};
use std::collections::{BTreeMap, BTreeSet};

/// The links that the tokens of `st` are stored as.
pub(crate) fn links(ir: &Ir, st: &ExecutionState) -> BTreeSet<RelationRow> {
    let id = |id: &String| -> i64 { id.parse().expect("engine object ids are decimal i64") };
    let mut out = BTreeSet::new();
    for p in &ir.places {
        for token in st.marking.get(&p.name).into_iter().flat_map(Tokens::tokens) {
            let others = token.iter().zip(&p.variables).skip(1);
            out.extend(others.map(|(other, variable)| {
                (id(&token[0]), id(other), p.name.clone(), variable.clone())
            }));
        }
    }
    out
}

/// Puts the tokens of `links`, which are all those of the objects `ids`, into `st`.
pub(crate) fn take(
    c: &mut impl postgres::GenericClient,
    ir: &Ir,
    ids: &[i64],
    mut links: Vec<RelationRow>,
    st: &mut ExecutionState,
) -> Result<(), EngineError> {
    let is_corr = |place: &str| ir.places.iter().any(|p| p.name == place && p.correlation);
    // The first object of an exclusive token has all its links. If the step does not name it, the step will be
    // refused, and the whole token is needed to say why.
    let firsts: Vec<i64> = links
        .iter()
        .filter(|r| !is_corr(&r.2))
        .map(|r| r.0)
        .filter(|id| !ids.contains(id))
        .collect();
    if !firsts.is_empty() {
        links.extend(store::relations(c, &firsts)?);
    }
    let mut found: BTreeMap<(&str, i64), BTreeMap<&str, i64>> = BTreeMap::new();
    for (first, other, place, variable) in &links {
        if is_corr(place) {
            st.marking
                .entry(place.to_string())
                .or_default()
                .insert(vec![first.to_string(), other.to_string()]);
            continue;
        }
        let token = found.entry((place, *first)).or_default();
        token.insert(variable, *other);
    }
    for ((place, first), others) in found {
        let p = ir.places.iter().find(|p| p.name == place);
        let others = p.into_iter().flat_map(|p| &p.variables).skip(1).map(|v| {
            let id = others.get(v.as_str()).map(i64::to_string);
            id.ok_or_else(|| {
                EngineError::NotAsProved(format!("a token in {place} has no object for `{v}`"))
            })
        });
        let token = std::iter::once(Ok(first.to_string())).chain(others);
        let token = token.collect::<Result<Vec<_>, _>>()?;
        st.marking
            .entry(place.to_string())
            .or_default()
            .insert(token);
    }
    Ok(())
}

/// The other objects of the tokens that `action` takes with the object `id` as its variable `known`: their variables and
/// the ids that callers know them by.
pub(crate) fn together(
    c: &mut impl postgres::GenericClient,
    ir: &Ir,
    action: &ActionIr,
    known: &str,
    id: i64,
) -> Result<BTreeMap<String, String>, EngineError> {
    let mut out = BTreeMap::new();
    for v in action.vectors.iter().filter(|v| v.input) {
        let p = &ir.places[v.place];
        let names: Vec<&str> = (v.variables.iter())
            .map(|&i| action.arc_variables[i].name.as_str())
            .collect();
        let Some(at) = names.iter().position(|n| *n == known) else {
            continue;
        };
        let here = |r: &RelationRow| r.2 == p.name;
        let mut first = id;
        if at > 0 {
            let links = store::relations(c, &[id])?;
            let link = links.iter().find(|r| here(r) && r.1 == id);
            first = link.map(|r| r.0).ok_or_else(|| {
                EngineError::NotAsProved(format!("an object in {} is in no token", p.name))
            })?;
            out.insert(names[0].to_string(), store::external_id(c, first)?);
        }
        for r in store::relations(c, &[first])?.iter().filter(|r| here(r)) {
            let i = p.variables.iter().position(|n| *n == r.3);
            if let Some(i) = i.filter(|i| *i != at) {
                out.insert(names[i].to_string(), store::external_id(c, r.1)?);
            }
        }
    }
    Ok(out)
}
