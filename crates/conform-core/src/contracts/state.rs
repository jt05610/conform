//! Execution state: separate from the immutable model.

use super::ids::*;
use super::messages::{Event, ObjectRecord};
use super::model::NormalizedModel;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The objects that a step takes or makes, by arc variable.
pub type Bindings = BTreeMap<ArcVariableName, ObjectSet>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionState {
    pub marking: BTreeMap<PlaceId, Tokens>,
    pub objects: BTreeMap<ObjectId, ObjectRecord>,
    pub events: Vec<Event>,
}

impl ExecutionState {
    pub fn initial(model: &NormalizedModel) -> Self {
        ExecutionState {
            marking: model
                .places
                .iter()
                .map(|p| (p.id.clone(), Tokens::default()))
                .collect(),
            ..Default::default()
        }
    }
}
