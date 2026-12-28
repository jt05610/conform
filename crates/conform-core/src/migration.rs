//! Resolved model migrations: the contract between the migration front end (`conform-proto`), the verifier and the
//! engine, and the pure function that moves one object across.

use crate::contracts::parse_decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationIr {
    pub from_hash: String,
    pub to_hash: String,
    pub mapping_hash: String,
    pub types: Vec<TypeMigration>,
    pub new_types: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeMigration {
    pub name: String,
    pub states: Vec<StateMapping>,
    pub attributes: Vec<AttributeMigration>,
    pub times: Vec<TimeMigration>,
    /// The references to other objects, which keep the ids that they hold.
    pub references: Vec<String>,
    pub dropped_fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateMapping {
    pub from: String,
    pub from_index: usize,
    pub to: String,
    pub to_index: usize,
    pub revives: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributeMigration {
    pub name: String,
    pub scale: u8,
    pub expr: LinearExpr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bool_value: Option<BoolValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoolValue {
    Const(bool),
    Old { name: String, negated: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeMigration {
    pub name: String,
    pub value: TimeValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeValue {
    EventTime,
    Old(String),
}

/// Sum of signed terms over the old object's own attributes and decimal constants. (The model's
/// `Expr` has no coefficients, which `quantity * 0.000001` needs, hence this type.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinearExpr {
    pub terms: Vec<LinearTerm>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinearTerm {
    pub negative: bool,
    pub coefficient: String,
    pub coefficient_scale: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<OldAttribute>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OldAttribute {
    pub name: String,
    pub scale: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    #[error("type `{0}` is not in the migration")]
    UnknownType(String),
    #[error("`{ty}` has no state `{state}` in the old model")]
    UnknownState { ty: String, state: String },
    #[error("`{ty}` object lacks attribute `{attribute}`")]
    MissingAttribute { ty: String, attribute: String },
    #[error("overflow computing `{ty}.{attribute}`")]
    Overflow { ty: String, attribute: String },
    #[error("malformed migration: {0}")]
    Malformed(String),
}

impl MigrationIr {
    pub fn compute_mapping_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut c = self.clone();
        c.mapping_hash = String::new();
        let json = serde_json::to_vec(&c).expect("migration IR serialises");
        let mut h = Sha256::new();
        h.update(b"conform-migration-v1\0");
        h.update(&json);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn seal(mut self) -> Self {
        self.mapping_hash = self.compute_mapping_hash();
        self
    }

    pub fn is_sealed(&self) -> bool {
        self.mapping_hash == self.compute_mapping_hash()
    }

    /// The references of `object_type` to other objects.
    pub fn references_of(&self, object_type: &str) -> &[String] {
        let of = self.types.iter().find(|t| t.name == object_type);
        of.map_or(&[], |t| &t.references)
    }

    pub fn apply_times<V: Clone>(
        &self,
        ty: &str,
        old: impl Fn(&str) -> Option<V>,
        now: &V,
    ) -> Result<BTreeMap<String, V>, ApplyError> {
        let t = self.type_named(ty)?;
        let value = |t: &TimeMigration| match &t.value {
            TimeValue::EventTime => Ok(now.clone()),
            TimeValue::Old(name) => old(name).ok_or_else(|| ApplyError::MissingAttribute {
                ty: ty.into(),
                attribute: name.clone(),
            }),
        };
        let times = t.times.iter();
        times.map(|t| Ok((t.name.clone(), value(t)?))).collect()
    }

    fn type_named(&self, ty: &str) -> Result<&TypeMigration, ApplyError> {
        let t = self.types.iter().find(|t| t.name == ty);
        t.ok_or_else(|| ApplyError::UnknownType(ty.into()))
    }

    /// Moves one object: new state and new modelled attribute values (scaled integers: the value
    /// times 10^scale, at the old scales in `attrs` and the new scales in the result).
    pub fn apply_object(
        &self,
        ty: &str,
        state: &str,
        attrs: &BTreeMap<String, i128>,
    ) -> Result<(String, BTreeMap<String, i128>), ApplyError> {
        let t = self.type_named(ty)?;
        let s =
            t.states
                .iter()
                .find(|s| s.from == state)
                .ok_or_else(|| ApplyError::UnknownState {
                    ty: ty.into(),
                    state: state.into(),
                })?;
        let mut out = BTreeMap::new();
        for a in &t.attributes {
            if let Some(b) = &a.bool_value {
                let v = match b {
                    BoolValue::Const(v) => *v,
                    BoolValue::Old { name, negated } => {
                        let x = attrs
                            .get(name)
                            .ok_or_else(|| ApplyError::MissingAttribute {
                                ty: ty.into(),
                                attribute: name.clone(),
                            })?;
                        (*x != 0) != *negated
                    }
                };
                out.insert(a.name.clone(), i128::from(v));
                continue;
            }
            let overflow = || ApplyError::Overflow {
                ty: ty.into(),
                attribute: a.name.clone(),
            };
            let mut sum: i128 = 0;
            for term in &a.expr.terms {
                let (c, cs) = parse_decimal(&term.coefficient)
                    .filter(|(_, cs)| *cs == term.coefficient_scale)
                    .ok_or_else(|| {
                        ApplyError::Malformed(format!("coefficient `{}`", term.coefficient))
                    })?;
                let (x, os) = match &term.attribute {
                    Some(o) => {
                        let v = attrs
                            .get(&o.name)
                            .ok_or_else(|| ApplyError::MissingAttribute {
                                ty: ty.into(),
                                attribute: o.name.clone(),
                            })?;
                        (*v, o.scale)
                    }
                    None => (1, 0),
                };
                let shift = a.scale.checked_sub(cs.saturating_add(os)).ok_or_else(|| {
                    ApplyError::Malformed(format!("`{}` is not exact at scale {}", a.name, a.scale))
                })?;
                let v = c
                    .checked_mul(x)
                    .and_then(|v| v.checked_mul(10i128.checked_pow(shift as u32)?))
                    .ok_or_else(overflow)?;
                sum = if term.negative {
                    sum.checked_sub(v)
                } else {
                    sum.checked_add(v)
                }
                .ok_or_else(overflow)?;
            }
            out.insert(a.name.clone(), sum);
        }
        Ok((s.to.clone(), out))
    }
}
