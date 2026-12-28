//! Identifier aliases, canonical object sets, schema-version helpers.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeSet;

pub type TransitionId = String;
pub type PlaceId = String;
pub type ObjectId = String;
pub type ObjectTypeName = String;
pub type ArcVariableName = String;

pub const SCHEMA_VERSION: u32 = 1;

pub fn de_schema_version<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let v = u64::deserialize(d)?;
    if v != u64::from(SCHEMA_VERSION) {
        return Err(D::Error::custom(format!(
            "unsupported schema_version {v}; this build supports {SCHEMA_VERSION}"
        )));
    }
    Ok(SCHEMA_VERSION)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectSet(BTreeSet<ObjectId>);

impl ObjectSet {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, id: impl Into<ObjectId>) -> bool {
        self.0.insert(id.into())
    }
    pub fn contains(&self, id: &str) -> bool {
        self.0.contains(id)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = &ObjectId> {
        self.0.iter()
    }
    pub fn as_set(&self) -> &BTreeSet<ObjectId> {
        &self.0
    }
}

impl<S: Into<ObjectId>> FromIterator<S> for ObjectSet {
    fn from_iter<T: IntoIterator<Item = S>>(iter: T) -> Self {
        ObjectSet(iter.into_iter().map(Into::into).collect())
    }
}

impl<'a> IntoIterator for &'a ObjectSet {
    type Item = &'a ObjectId;
    type IntoIter = std::collections::btree_set::Iter<'a, ObjectId>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// The tokens in a place. Each is a vector of ids, one for each kind in the place type.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens(BTreeSet<Vec<ObjectId>>);

impl Tokens {
    pub fn insert(&mut self, token: Vec<ObjectId>) -> bool {
        self.0.insert(token)
    }
    pub fn remove(&mut self, token: &[ObjectId]) -> bool {
        self.0.remove(token)
    }
    pub fn has(&self, token: &[ObjectId]) -> bool {
        self.0.contains(token)
    }
    pub fn tokens(&self) -> impl Iterator<Item = &Vec<ObjectId>> {
        self.0.iter()
    }
    /// The number of tokens.
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// The object is in one of the tokens.
    pub fn contains(&self, id: &str) -> bool {
        // All tokens of a place are equally long; a place of one kind is looked up, not searched.
        match self.0.first() {
            Some(t) if t.len() == 1 => self.0.contains(&[id.to_owned()][..]),
            _ => self.iter().any(|i| i == id),
        }
    }
    /// The objects in the tokens.
    pub fn iter(&self) -> impl Iterator<Item = &ObjectId> {
        self.0.iter().flatten()
    }
}

impl<'a> IntoIterator for &'a Tokens {
    type Item = &'a ObjectId;
    type IntoIter = std::iter::Flatten<std::collections::btree_set::Iter<'a, Vec<ObjectId>>>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().flatten()
    }
}

impl Serialize for ObjectSet {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter())
    }
}

impl<'de> Deserialize<'de> for ObjectSet {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Vec::<String>::deserialize(d)?;
        let mut set = BTreeSet::new();
        for id in v {
            if id.trim().is_empty() {
                return Err(D::Error::custom("object IDs must be nonempty strings"));
            }
            if !set.insert(id.clone()) {
                return Err(D::Error::custom(format!(
                    "object set contains duplicate ID {id:?}; arc variable bindings are sets"
                )));
            }
        }
        Ok(ObjectSet(set))
    }
}
