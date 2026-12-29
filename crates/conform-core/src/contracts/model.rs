//! Normalized, immutable model: the output of compiling a model.

use super::error::{ContractError, Diagnostic};
use super::ids::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectTypeDecl {
    pub name: ObjectTypeName,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<AttributeDecl>,
}

pub const MAX_SCALE: u8 = 18;

/// A `google.protobuf.Timestamp` or `Duration` field. The checker counts either as whole
/// milliseconds (a timestamp since the Unix epoch), an integer of scale 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeKind {
    Timestamp,
    Duration,
}

/// A numeric attribute: an exact fixed-point number with `scale` fractional
/// digits (`scale = 0` is an integer). Stored as a scaled `i128`; no rounding
/// ever happens, values with more fractional digits are rejected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributeDecl {
    pub name: String,
    #[serde(default)]
    pub scale: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub boolean: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeKind>,
    /// The external id of an object of another module: a string, stored as it is, never a number.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reference: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDecl {
    pub name: String,
    #[serde(default)]
    pub scale: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub boolean: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeKind>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reference: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operand", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operand {
    Const {
        value: String,
    },
    Param {
        name: String,
    },
    Attr {
        arc_variable: ArcVariableName,
        attribute: String,
    },
    Own {
        attribute: String,
    },
    EventTime,
    /// The id of the object itself: a reference is compared with it or set to it.
    Id {
        arc_variable: ArcVariableName,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    #[serde(default, skip_serializing_if = "is_false")]
    pub negative: bool,
    #[serde(flatten)]
    pub operand: Operand,
}

impl Expr {
    /// The arc variable whose id the expression is.
    pub fn id_of(&self) -> Option<&str> {
        match &self.terms[..] {
            [Term {
                negative: false,
                operand: Operand::Id { arc_variable },
            }] => Some(arc_variable),
            _ => None,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expr {
    pub terms: Vec<Term>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn symbol(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guard {
    pub left: Expr,
    pub op: CmpOp,
    pub right: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateOp {
    Set,
    Add,
    Sub,
}

/// Attribute update applied atomically with the firing. Every right-hand side
/// reads the pre-firing state (simultaneous assignment).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub arc_variable: ArcVariableName,
    pub attribute: String,
    pub op: UpdateOp,
    pub value: Expr,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvariantDecl {
    pub name: String,
    pub object_type: ObjectTypeName,
    pub left: Expr,
    pub op: CmpOp,
    pub right: Expr,
}

pub fn parse_const(text: &str) -> Option<(i128, u8)> {
    match text {
        "true" => Some((1, 0)),
        "false" => Some((0, 0)),
        _ => parse_decimal(text),
    }
}

pub fn parse_decimal(text: &str) -> Option<(i128, u8)> {
    let (neg, body) = match text.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, text),
    };
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, f),
        None => (body, ""),
    };
    let ok = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !ok(int) || !ok(frac) || (body.contains('.') && frac.is_empty()) {
        return None;
    }
    if frac.len() > MAX_SCALE as usize {
        return None;
    }
    let digits = format!("{int}{frac}");
    let v: i128 = digits.parse().ok()?;
    Some((if neg { -v } else { v }, frac.len() as u8))
}

pub fn format_decimal(value: i128, scale: u8) -> String {
    let neg = value < 0;
    let mag = value.unsigned_abs().to_string();
    let scale = scale as usize;
    let padded = if mag.len() <= scale {
        format!("{}{}", "0".repeat(scale + 1 - mag.len()), mag)
    } else {
        mag
    };
    let (i, f) = padded.split_at(padded.len() - scale);
    let body = if scale == 0 {
        i.to_string()
    } else {
        format!("{i}.{f}")
    };
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

fn is_first(i: &usize) -> bool {
    *i == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceDecl {
    pub id: PlaceId,
    /// The kinds of the ids in a token, in their order.
    pub place_type: Vec<ObjectTypeName>,
    pub state: String,
    /// The time, in milliseconds since the Unix epoch, by which an object in this place has to
    /// leave it: an expression over the object's own attributes (`Operand::Own`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leave_by: Option<Expr>,
    /// Which object of a token `leave_by` reads, as an index into `place_type`.
    #[serde(default, skip_serializing_if = "is_first")]
    pub leave_by_of: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_leave_by: Vec<TransitionId>,
    /// Correlation place: tokens are id pairs that do not replace their objects' own states.
    #[serde(default, skip_serializing_if = "is_false")]
    pub correlation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectFilter {
    pub attribute: String,
    pub value: Expr,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectDecl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<SelectFilter>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArcVariableDecl {
    pub name: ArcVariableName,
    pub object_type: ObjectTypeName,
    pub min: u32,
    pub max: u32,
    #[serde(default, skip_serializing_if = "InputMode::is_all")]
    pub input: InputMode,
    /// State-preserving: the firing puts every bound object back into the input place or places it
    /// was taken from. Such an arc variable has input arcs and no output arc.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve: bool,
    /// Exact synchronization: bind every token matching all input arcs of this variable (and
    /// `filter`, if present), possibly empty (`min == 0`, `max == u32::MAX`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<SelectDecl>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    All,
    Any,
    /// Every token in one unary input place must participate.
    WholePlace,
}

impl InputMode {
    pub fn is_all(&self) -> bool {
        *self == InputMode::All
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArcDirection {
    Input,
    Output,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArcDecl {
    pub id: String,
    pub direction: ArcDirection,
    pub place: PlaceId,
    /// One for each kind in the type of the place. A variable stands for the same objects on every arc of the
    /// transition.
    pub variables: Vec<ArcVariableName>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionDecl {
    pub id: TransitionId,
    pub activity: String,
    pub arc_variables: Vec<ArcVariableDecl>,
    pub arcs: Vec<ArcDecl>,
    #[serde(default)]
    pub creates: Vec<ArcVariableName>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<Guard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<Update>,
}

impl ArcDecl {
    pub fn has(&self, arc_variable: &str) -> bool {
        self.variables.iter().any(|v| v == arc_variable)
    }
}

impl TransitionDecl {
    pub fn arc_variable(&self, name: &str) -> Option<&ArcVariableDecl> {
        self.arc_variables.iter().find(|r| r.name == name)
    }
    pub fn is_created(&self, arc_variable: &str) -> bool {
        self.creates.iter().any(|c| c == arc_variable)
    }
    pub fn input_places<'a>(
        &'a self,
        arc_variable: &'a str,
    ) -> impl Iterator<Item = &'a PlaceId> + 'a {
        self.arcs
            .iter()
            .filter(move |a| a.has(arc_variable) && a.direction == ArcDirection::Input)
            .map(|a| &a.place)
    }
    pub fn output_places<'a>(
        &'a self,
        arc_variable: &'a str,
    ) -> impl Iterator<Item = &'a PlaceId> + 'a {
        self.arcs
            .iter()
            .filter(move |a| a.has(arc_variable) && a.direction == ArcDirection::Output)
            .map(|a| &a.place)
    }
}

/// Completion semantics. At the end of a complete run every object must hold
/// at least one token, **all** of whose places are in `terminal_places`. Objects with any
/// token elsewhere are reported as leftover non-terminal tokens (an extra terminal token does
/// not excuse them).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionSpec {
    #[serde(default)]
    pub terminal_places: Vec<PlaceId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizedModel {
    #[serde(deserialize_with = "de_schema_version")]
    pub schema_version: u32,
    pub name: String,
    pub net_id: String,
    pub object_types: Vec<ObjectTypeDecl>,
    pub places: Vec<PlaceDecl>,
    pub transitions: Vec<TransitionDecl>,
    #[serde(default)]
    pub completion: CompletionSpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invariants: Vec<InvariantDecl>,
}

impl NormalizedModel {
    pub fn uses_quantities(&self) -> bool {
        !self.invariants.is_empty()
            || self.object_types.iter().any(|t| !t.attributes.is_empty())
            || self
                .transitions
                .iter()
                .any(|t| !t.params.is_empty() || !t.guards.is_empty() || !t.updates.is_empty())
    }
    pub fn object_type(&self, name: &str) -> Option<&ObjectTypeDecl> {
        self.object_types.iter().find(|t| t.name == name)
    }
    pub fn place(&self, id: &str) -> Option<&PlaceDecl> {
        self.places.iter().find(|p| p.id == id)
    }
    pub fn transition(&self, id: &str) -> Option<&TransitionDecl> {
        self.transitions.iter().find(|t| t.id == id)
    }
    pub fn transition_by_activity(&self, activity: &str) -> Option<&TransitionDecl> {
        self.transitions.iter().find(|t| t.activity == activity)
    }

    pub fn from_json_str(text: &str) -> Result<Self, ContractError> {
        let m: NormalizedModel = serde_json::from_str(text).map_err(|e| ContractError::Json {
            path: "<model>".into(),
            message: e.to_string(),
        })?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> Result<(), ContractError> {
        let mut d: Vec<Diagnostic> = Vec::new();
        let dup = |d: &mut Vec<Diagnostic>, what: &str, loc: String, id: &str| {
            d.push(
                Diagnostic::new("duplicate_id", loc, format!("duplicate {what} {id:?}"))
                    .with_hint("IDs must be unique so references are unambiguous"),
            );
        };
        let mut types = BTreeSet::new();
        for (i, t) in self.object_types.iter().enumerate() {
            if t.name.trim().is_empty() {
                d.push(Diagnostic::new(
                    "empty_name",
                    format!("/object_types/{i}/name"),
                    "object type name is empty",
                ));
            } else if !types.insert(t.name.as_str()) {
                dup(&mut d, "object type", format!("/object_types/{i}"), &t.name);
            }
        }
        let mut place_ids = BTreeSet::new();
        for (i, p) in self.places.iter().enumerate() {
            if !place_ids.insert(p.id.as_str()) {
                dup(&mut d, "place", format!("/places/{i}"), &p.id);
            }
            if p.place_type.is_empty() {
                d.push(Diagnostic::new(
                    "empty_place_type",
                    format!("/places/{i}/place_type"),
                    format!("place {:?} has no object type", p.id),
                ));
            }
            for ty in p.place_type.iter().filter(|t| !types.contains(t.as_str())) {
                d.push(
                    Diagnostic::new(
                        "unknown_type",
                        format!("/places/{i}/place_type"),
                        format!("place {:?} has undeclared object type {ty:?}", p.id),
                    )
                    .with_hint(format!("declared types: {types:?}")),
                );
            }
            if p.leave_by.is_some() && p.leave_by_of >= p.place_type.len() {
                d.push(Diagnostic::new(
                    "bad_option",
                    format!("/places/{i}/leave_by_of"),
                    format!("a token in {:?} has no object {}", p.id, p.leave_by_of),
                ));
            }
            if p.correlation && p.place_type.len() != 2 {
                d.push(Diagnostic::new(
                    "bad_place",
                    format!("/places/{i}/correlation"),
                    format!(
                        "correlation place {:?} must hold pairs of two object types",
                        p.id
                    ),
                ));
            }
            if p.correlation && (p.leave_by.is_some() || !p.on_leave_by.is_empty()) {
                d.push(Diagnostic::new(
                    "bad_place",
                    format!("/places/{i}/correlation"),
                    format!(
                        "correlation place {:?} cannot have leave_by or on_leave_by",
                        p.id
                    ),
                ));
            }
        }
        let mut tids = BTreeSet::new();
        let mut activities = BTreeSet::new();
        let mut arc_ids = BTreeSet::new();
        for (ti, t) in self.transitions.iter().enumerate() {
            let at = format!("/transitions/{ti}");
            if !tids.insert(t.id.as_str()) {
                dup(&mut d, "transition", at.clone(), &t.id);
            }
            if place_ids.contains(t.id.as_str()) {
                d.push(Diagnostic::new(
                    "id_collision",
                    at.clone(),
                    format!("transition id {:?} collides with a place id", t.id),
                ));
            }
            if t.activity.trim().is_empty() {
                d.push(Diagnostic::new(
                    "empty_name",
                    format!("{at}/activity"),
                    format!("transition {:?} has an empty activity label", t.id),
                ));
            } else if !activities.insert(t.activity.as_str()) {
                d.push(Diagnostic::new("ambiguous_activity", format!("{at}/activity"),
                    format!("activity label {:?} is used by more than one transition", t.activity))
                    .with_hint("observed events are mapped to transitions by activity label, so labels must be unique"));
            }
            if t.arc_variables.is_empty() {
                d.push(Diagnostic::new(
                    "no_arc_variables",
                    format!("{at}/arc_variables"),
                    format!("transition {:?} declares no arc variable bindings", t.id),
                ));
            }
            let mut arc_variables = BTreeMap::new();
            for (ri, r) in t.arc_variables.iter().enumerate() {
                if arc_variables.insert(r.name.as_str(), r).is_some() {
                    dup(
                        &mut d,
                        "arc_variable",
                        format!("{at}/arc_variables/{ri}"),
                        &r.name,
                    );
                }
                if !types.contains(r.object_type.as_str()) {
                    d.push(Diagnostic::new(
                        "unknown_type",
                        format!("{at}/arc_variables/{ri}/object_type"),
                        format!(
                            "arc variable {:?} of {:?} has undeclared type {:?}",
                            r.name, t.id, r.object_type
                        ),
                    ));
                }
                if r.max < r.min || r.max == 0 {
                    d.push(
                        Diagnostic::new(
                            "bad_cardinality",
                            format!("{at}/arc_variables/{ri}"),
                            format!(
                                "arc variable {:?} of {:?} has cardinality {}..{}",
                                r.name, t.id, r.min, r.max
                            ),
                        )
                        .with_hint("require min <= max and max >= 1"),
                    );
                }
            }
            let mut seen_arcs = BTreeSet::new();
            let mut arc_variables_with_arc = BTreeSet::new();
            for (ai, a) in t.arcs.iter().enumerate() {
                let loc = format!("{at}/arcs/{ai}");
                if !arc_ids.insert(a.id.as_str()) {
                    dup(&mut d, "arc", loc.clone(), &a.id);
                }
                let place = self.place(&a.place);
                for v in a
                    .variables
                    .iter()
                    .filter(|v| !arc_variables.contains_key(v.as_str()))
                {
                    d.push(Diagnostic::new(
                        "unknown_arc_variable",
                        format!("{loc}/variables"),
                        format!(
                            "arc {:?} references arc variable {v:?} which {:?} does not declare",
                            a.id, t.id
                        ),
                    ));
                }
                if place.is_none() {
                    d.push(Diagnostic::new(
                        "unknown_place",
                        format!("{loc}/place"),
                        format!("arc {:?} references undeclared place {:?}", a.id, a.place),
                    ));
                }
                let known: Option<Vec<&ArcVariableDecl>> = a
                    .variables
                    .iter()
                    .map(|v| arc_variables.get(v.as_str()).copied())
                    .collect();
                if let (Some(vars), Some(p)) = (known, place) {
                    if !vars.iter().map(|r| &r.object_type).eq(&p.place_type) {
                        let has: Vec<_> = vars.iter().map(|r| &r.object_type).collect();
                        d.push(Diagnostic::new(
                            "arc_type_mismatch",
                            loc.clone(),
                            format!(
                                "arc {:?}: arc variables {:?} have type {has:?} but place {:?} has type {:?}",
                                a.id, a.variables, p.id, p.place_type
                            ),
                        ));
                    }
                    // Exclusive shared places hold scalar tokens; correlation places may bind at most one `select` variable.
                    if vars.len() > 1 {
                        if p.correlation {
                            let selected = vars.iter().filter(|r| r.select.is_some()).count();
                            if selected > 1 {
                                d.push(Diagnostic::new(
                                    "joint_arc_not_single",
                                    loc.clone(),
                                    format!(
                                        "correlation arc {:?} may bind at most one select variable",
                                        a.id
                                    ),
                                ));
                            }
                            for r in vars
                                .iter()
                                .filter(|r| r.select.is_none() && (r.min, r.max) != (1, 1))
                            {
                                d.push(Diagnostic::new(
                                    "joint_arc_not_single",
                                    loc.clone(),
                                    format!(
                                        "arc variable {:?} in correlation arc {:?} must be scalar or select",
                                        r.name, a.id
                                    ),
                                ));
                            }
                        } else {
                            // It may come from one of several places, but not as a part of a token there.
                            let one_of = a.direction == ArcDirection::Input;
                            for r in vars.iter().filter(|r| {
                                (r.min, r.max) != (1, 1)
                                    || r.preserve
                                    || one_of && !r.input.is_all()
                            }) {
                                d.push(Diagnostic::new(
                                    "joint_arc_not_single",
                                    loc.clone(),
                                    format!("arc variable {:?} is in a token with others, so it has to stand for one object and move", r.name),
                                ));
                            }
                        }
                    }
                }
                if !seen_arcs.insert((a.direction as u8, a.place.as_str(), a.variables.as_slice()))
                {
                    d.push(
                        Diagnostic::new(
                            "duplicate_arc",
                            loc.clone(),
                            format!(
                                "parallel duplicate arc for arc variables {:?} and place {:?}",
                                a.variables, a.place
                            ),
                        )
                        .with_hint("weighted/parallel arcs are unsupported"),
                    );
                }
                arc_variables_with_arc.extend(a.variables.iter().map(String::as_str));
                for v in a
                    .variables
                    .iter()
                    .filter(|v| a.direction == ArcDirection::Input && t.is_created(v))
                {
                    d.push(Diagnostic::new("created_arc_variable_has_input", loc.clone(),
                        format!("arc variable {v:?} is created by {:?} but also consumed from place {:?}", t.id, a.place))
                        .with_hint("created objects do not exist before firing; remove the input arc or the creation declaration"));
                }
            }
            let is_corr = |place: &PlaceId| self.place(place).is_some_and(|p| p.correlation);
            // With tokens of several ids in exclusive shared places an object could get lost, or be in two places:
            // it has one lifecycle token before and after.
            if t.arcs
                .iter()
                .any(|a| a.variables.len() > 1 && !is_corr(&a.place))
            {
                for r in &t.arc_variables {
                    let (i, o) = (
                        t.input_places(&r.name).filter(|p| !is_corr(p)).count(),
                        t.output_places(&r.name).filter(|p| !is_corr(p)).count(),
                    );
                    if i == 0 && o == 0 && !t.is_created(&r.name) {
                        continue;
                    }
                    let taken = if t.is_created(&r.name) {
                        i == 0
                    } else {
                        i == 1 || i > 1 && !r.input.is_all()
                    };
                    if !taken || o != usize::from(!r.preserve) {
                        d.push(
                            Diagnostic::new(
                                "object_not_conserved",
                                format!("{at}/arcs"),
                                format!(
                                    "{:?} takes {:?} from {i} places and puts it into {o}",
                                    t.id, r.name
                                ),
                            )
                            .with_hint(
                                "each object is in exactly one token before firing and after it",
                            ),
                        );
                    }
                }
            }
            for r in &t.arc_variables {
                let non_corr_in = t.input_places(&r.name).filter(|p| !is_corr(p)).count();
                let non_corr_out = t.output_places(&r.name).filter(|p| !is_corr(p)).count();
                let corr_in = t.input_places(&r.name).filter(|p| is_corr(p)).count();
                if r.preserve && (t.is_created(&r.name) || non_corr_in == 0 || non_corr_out > 0) {
                    d.push(Diagnostic::new(
                        "bad_preserve",
                        format!("{at}/arc_variables"),
                        format!(
                            "arc variable {:?} of {:?} preserves state, so it must consume an existing object and have no output arc",
                            r.name, t.id
                        ),
                    ));
                }
                if r.input == InputMode::WholePlace
                    && (non_corr_in != 1 || corr_in != 0 || r.min != 1 || r.max != u32::MAX)
                {
                    d.push(Diagnostic::new(
                        "bad_arc",
                        format!("{at}/arc_variables"),
                        "All requires one variable input arc",
                    ));
                }
                if let Some(sel) = &r.select {
                    if t.is_created(&r.name)
                        || r.input == InputMode::WholePlace
                        || r.min != 0
                        || r.max != u32::MAX
                        || (non_corr_in == 0 && corr_in == 0)
                        || (sel.filter.is_none() && corr_in == 0)
                    {
                        d.push(Diagnostic::new(
                            "bad_arc",
                            format!("{at}/arc_variables"),
                            format!(
                                "select arc variable {:?} of {:?} requires existing input tokens (0..*) with a filter or correlation input",
                                r.name, t.id
                            ),
                        ));
                    }
                }
                if r.input == InputMode::Any && non_corr_in < 2 {
                    d.push(Diagnostic::new(
                        "any_needs_two_inputs",
                        format!("{at}/arc_variables"),
                        format!(
                            "arc variable {:?} of {:?} has input `any` but fewer than 2 input arcs",
                            r.name, t.id
                        ),
                    ));
                }
                if !arc_variables_with_arc.contains(r.name.as_str()) {
                    d.push(Diagnostic::new("ambiguous_binding", format!("{at}/arc_variables"),
                        format!("arc variable {:?} of {:?} appears on no arc, so its eligibility is undefined", r.name, t.id))
                        .with_hint("every arc variable must be connected to a place by a native arc"));
                }
            }
            for (ci, c) in t.creates.iter().enumerate() {
                if !arc_variables.contains_key(c.as_str()) {
                    d.push(Diagnostic::new(
                        "unknown_arc_variable",
                        format!("{at}/creates/{ci}"),
                        format!("creation declaration names undeclared arc variable {c:?}"),
                    ));
                }
            }
        }
        for (list, name) in [(&self.completion.terminal_places, "terminal_places")] {
            for (i, p) in list.iter().enumerate() {
                if !place_ids.contains(p.as_str()) {
                    d.push(Diagnostic::new(
                        "unknown_place",
                        format!("/completion/{name}/{i}"),
                        format!("completion references undeclared place {p:?}"),
                    ));
                }
            }
        }
        for t in &self.object_types {
            let has = |list: &Vec<PlaceId>| {
                list.iter().any(|p| {
                    self.place(p)
                        .is_some_and(|pl| pl.place_type.contains(&t.name))
                })
            };
            if !has(&self.completion.terminal_places) {
                d.push(Diagnostic::new(
                    "no_terminal_place",
                    "/completion/terminal_places",
                    format!(
                        "type {:?} has no terminal place, so no run can complete",
                        t.name
                    ),
                ))
            }
        }
        self.validate_quantities(&mut d);
        ContractError::from_diagnostics(d)
    }

    fn validate_quantities(&self, d: &mut Vec<Diagnostic>) {
        let mut err = |code: &str, loc: String, msg: String| {
            d.push(Diagnostic::new(code, loc, msg));
        };
        for (ti, t) in self.object_types.iter().enumerate() {
            let mut names = BTreeSet::new();
            for (ai, a) in t.attributes.iter().enumerate() {
                let loc = format!("/object_types/{ti}/attributes/{ai}");
                if !names.insert(a.name.as_str()) {
                    err(
                        "duplicate_id",
                        loc.clone(),
                        format!("duplicate attribute {:?} on {:?}", a.name, t.name),
                    );
                }
                if a.scale > MAX_SCALE {
                    err(
                        "bad_scale",
                        loc,
                        format!(
                            "attribute {:?} scale {} exceeds {MAX_SCALE}",
                            a.name, a.scale
                        ),
                    );
                }
            }
        }
        let attr_scale = |ty: &str, name: &str| -> Option<u8> {
            self.object_type(ty)?
                .attributes
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.scale)
        };
        let expr_scale = |e: &Expr,
                          t: Option<&TransitionDecl>,
                          own: Option<&str>,
                          reading_pre_state: bool|
         -> Result<u8, String> {
            if e.terms.is_empty() {
                return Err("empty expression".into());
            }
            let mut scale = 0u8;
            for term in &e.terms {
                let sc = match &term.operand {
                    Operand::Const { value } => parse_const(value)
                        .map(|(_, s)| s)
                        .ok_or_else(|| format!("bad decimal literal {value:?}"))?,
                    Operand::Param { name } => {
                        let t = t.ok_or("parameters are not allowed in invariants")?;
                        t.params
                            .iter()
                            .find(|p| &p.name == name)
                            .map(|p| p.scale)
                            .ok_or_else(|| format!("unknown parameter {name:?}"))?
                    }
                    Operand::Attr {
                        arc_variable,
                        attribute,
                    } => {
                        let t = t.ok_or("arc variable attributes are not allowed in invariants")?;
                        let r = t
                            .arc_variable(arc_variable)
                            .ok_or_else(|| format!("unknown arc variable {arc_variable:?}"))?;
                        if r.max != 1 {
                            return Err(format!(
                                "arc variable {arc_variable:?} is a set; attributes need a single object"
                            ));
                        }
                        if reading_pre_state && t.is_created(arc_variable) {
                            return Err(format!("arc variable {arc_variable:?} is created by this action; its attributes cannot be read"));
                        }
                        attr_scale(&r.object_type, attribute).ok_or_else(|| {
                            format!("type {:?} has no attribute {attribute:?}", r.object_type)
                        })?
                    }
                    Operand::Own { attribute } => {
                        let ty = own.ok_or(
                            "`own` attributes are only allowed in invariants and leave_by",
                        )?;
                        attr_scale(ty, attribute)
                            .ok_or_else(|| format!("type {ty:?} has no attribute {attribute:?}"))?
                    }
                    Operand::EventTime => {
                        if t.is_none() {
                            return Err("the event time is only read by an action".into());
                        }
                        0
                    }
                    Operand::Id { .. } => {
                        return Err("an id is only compared with a reference or set as one".into())
                    }
                };
                scale = scale.max(sc);
            }
            Ok(scale)
        };
        let is_ref_attr = |ty_name: &str, attribute: &str| {
            self.object_type(ty_name).is_some_and(|ty| {
                ty.attributes
                    .iter()
                    .any(|a| a.name == attribute && a.reference)
            })
        };
        let refers = |t: &TransitionDecl, v: &str, attribute: &str| {
            t.arc_variable(v)
                .filter(|r| r.max == 1)
                .is_some_and(|r| is_ref_attr(&r.object_type, attribute))
        };
        let one = |t: &TransitionDecl, v: &str| {
            t.arc_variable(v).is_some_and(|r| (r.min, r.max) == (1, 1))
        };
        let simple_reference = |t: &TransitionDecl, e: &Expr| {
            let [Term {
                negative: false,
                operand:
                    Operand::Attr {
                        arc_variable,
                        attribute,
                    },
            }] = &e.terms[..]
            else {
                return false;
            };
            refers(t, arc_variable, attribute)
                && one(t, arc_variable)
                && !t.is_created(arc_variable)
        };
        let uses_reference = |t: &TransitionDecl, e: &Expr| {
            e.terms.iter().any(|term| match &term.operand {
                Operand::Attr {
                    arc_variable,
                    attribute,
                } => refers(t, arc_variable, attribute),
                _ => false,
            })
        };
        for (ti, t) in self.transitions.iter().enumerate() {
            let at = format!("/transitions/{ti}");
            let mut pnames = BTreeSet::new();
            for (pi, p) in t.params.iter().enumerate() {
                let loc = format!("{at}/params/{pi}");
                if !pnames.insert(p.name.as_str()) {
                    err(
                        "duplicate_id",
                        loc.clone(),
                        format!("duplicate parameter {:?} on {:?}", p.name, t.id),
                    );
                }
                if t.arc_variable(&p.name).is_some() {
                    err(
                        "duplicate_id",
                        loc.clone(),
                        format!(
                            "parameter {:?} has the name of an arc variable of {:?}",
                            p.name, t.id
                        ),
                    );
                }
                if p.scale > MAX_SCALE {
                    err(
                        "bad_scale",
                        loc,
                        format!(
                            "parameter {:?} scale {} exceeds {MAX_SCALE}",
                            p.name, p.scale
                        ),
                    );
                }
            }
            for (gi, g) in t.guards.iter().enumerate() {
                if let Some(v) = g.right.id_of() {
                    let reference = matches!(&g.left.terms[..], [Term { negative: false, operand: Operand::Attr { arc_variable, attribute } }]
                        if refers(t, arc_variable, attribute) && !t.is_created(arc_variable));
                    if !(reference && one(t, v) && matches!(g.op, CmpOp::Eq | CmpOp::Ne)) {
                        err(
                            "bad_guard",
                            format!("{at}/guards/{gi}"),
                            format!("guard of {:?}: an id is only compared with a reference, by == or !=", t.id),
                        );
                    }
                    continue;
                }
                if uses_reference(t, &g.left) || uses_reference(t, &g.right) {
                    if !(simple_reference(t, &g.left)
                        && simple_reference(t, &g.right)
                        && matches!(g.op, CmpOp::Eq | CmpOp::Ne))
                    {
                        err(
                            "bad_guard",
                            format!("{at}/guards/{gi}"),
                            format!(
                                "guard of {:?}: references are compared only with another reference, by == or !=",
                                t.id
                            ),
                        );
                    }
                    continue;
                }
                for (side, e) in [("left", &g.left), ("right", &g.right)] {
                    if let Err(m) = expr_scale(e, Some(t), None, true) {
                        err(
                            "bad_guard",
                            format!("{at}/guards/{gi}/{side}"),
                            format!("guard of {:?}: {m}", t.id),
                        );
                    }
                }
            }
            for (ri, r) in t.arc_variables.iter().enumerate() {
                if let Some(filter) = r.select.as_ref().and_then(|s| s.filter.as_ref()) {
                    let loc = format!("{at}/arc_variables/{ri}/select");
                    let lhs_ok = is_ref_attr(&r.object_type, &filter.attribute);
                    let rhs_ok = match &filter.value.terms[..] {
                        [Term {
                            negative: false,
                            operand: Operand::Param { name },
                        }] => t.params.iter().any(|p| p.name == *name && p.reference),
                        [Term {
                            negative: false,
                            operand: Operand::Id { arc_variable },
                        }] => {
                            arc_variable != &r.name
                                && one(t, arc_variable)
                                && !t.is_created(arc_variable)
                        }
                        [Term {
                            negative: false,
                            operand:
                                Operand::Attr {
                                    arc_variable,
                                    attribute,
                                },
                        }] => {
                            arc_variable != &r.name
                                && one(t, arc_variable)
                                && !t.is_created(arc_variable)
                                && refers(t, arc_variable, attribute)
                        }
                        _ => false,
                    };
                    if !(lhs_ok && rhs_ok) {
                        err(
                            "bad_arc",
                            loc,
                            format!(
                                "select of {:?} on {:?}: where must equate a reference attribute with a reference parameter, scalar id, or scalar reference attribute",
                                r.name, t.id
                            ),
                        );
                    }
                }
            }
            let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
            for (ui, u) in t.updates.iter().enumerate() {
                let loc = format!("{at}/updates/{ui}");
                let Some(r) = t.arc_variable(&u.arc_variable) else {
                    err(
                        "bad_update",
                        loc,
                        format!(
                            "update of {:?} names unknown arc variable {:?}",
                            t.id, u.arc_variable
                        ),
                    );
                    continue;
                };
                let Some(sc) = attr_scale(&r.object_type, &u.attribute) else {
                    err(
                        "bad_update",
                        loc,
                        format!(
                            "type {:?} has no attribute {:?}",
                            r.object_type, u.attribute
                        ),
                    );
                    continue;
                };
                if !seen.insert((u.arc_variable.as_str(), u.attribute.as_str())) {
                    err(
                        "bad_update",
                        loc.clone(),
                        format!(
                            "{}.{} is updated twice in {:?}",
                            u.arc_variable, u.attribute, t.id
                        ),
                    );
                }
                if t.is_created(&u.arc_variable) && u.op != UpdateOp::Set {
                    err(
                        "bad_update",
                        loc.clone(),
                        format!(
                            "{}.{} belongs to a created object; initialize it with `=`",
                            u.arc_variable, u.attribute
                        ),
                    );
                }
                if let Some(v) = u.value.id_of() {
                    if !(one(t, v)
                        && u.op == UpdateOp::Set
                        && is_ref_attr(&r.object_type, &u.attribute))
                    {
                        err(
                            "bad_update",
                            loc,
                            format!("update of {:?}: only a reference is set to an id", t.id),
                        );
                    }
                    continue;
                }
                match expr_scale(&u.value, Some(t), None, true) {
                    Err(m) => err("bad_update", loc, format!("update of {:?}: {m}", t.id)),
                    Ok(vs) if vs > sc => err(
                        "scale_mismatch",
                        loc,
                        format!("value with {vs} fractional digits does not fit {}.{} (scale {sc}); no rounding is done", u.arc_variable, u.attribute),
                    ),
                    Ok(_) => {}
                }
            }
            for r in t.arc_variables.iter().filter(|r| t.is_created(&r.name)) {
                if let Some(ty) = self.object_type(&r.object_type) {
                    for a in &ty.attributes {
                        let n = t
                            .updates
                            .iter()
                            .filter(|u| {
                                u.arc_variable == r.name
                                    && u.attribute == a.name
                                    && u.op == UpdateOp::Set
                            })
                            .count();
                        if n == 0 {
                            err(
                                "attribute_uninitialized",
                                at.clone(),
                                format!(
                                    "{:?} creates {:?} but never sets attribute {:?}",
                                    t.id, r.name, a.name
                                ),
                            );
                        }
                    }
                }
            }
        }
        for (pi, p) in self.places.iter().enumerate() {
            if let Some(e) = &p.leave_by {
                let ty = p.place_type.get(p.leave_by_of);
                if let Err(m) = expr_scale(e, None, ty.map(String::as_str), false) {
                    err(
                        "bad_invariant",
                        format!("/places/{pi}/leave_by"),
                        format!("leave_by of {:?}: {m}", p.id),
                    );
                }
            }
            if !p.on_leave_by.is_empty() && p.leave_by.is_none() {
                err(
                    "bad_option",
                    format!("/places/{pi}/on_leave_by"),
                    format!(
                        "on_leave_by of {:?} requires leave_by on the same place",
                        p.id
                    ),
                );
            }
            for tid in &p.on_leave_by {
                if self.transition(tid).is_none() {
                    err(
                        "unknown_transition",
                        format!("/places/{pi}/on_leave_by"),
                        format!(
                            "on_leave_by of {:?} names undeclared transition {:?}",
                            p.id, tid
                        ),
                    );
                }
            }
        }
        let mut inames = BTreeSet::new();
        for (ii, inv) in self.invariants.iter().enumerate() {
            let loc = format!("/invariants/{ii}");
            if !inames.insert(inv.name.as_str()) {
                err(
                    "duplicate_id",
                    loc.clone(),
                    format!("duplicate invariant {:?}", inv.name),
                );
            }
            if self.object_type(&inv.object_type).is_none() {
                err(
                    "unknown_type",
                    loc.clone(),
                    format!(
                        "invariant {:?} names undeclared type {:?}",
                        inv.name, inv.object_type
                    ),
                );
                continue;
            }
            for (side, e) in [("left", &inv.left), ("right", &inv.right)] {
                if let Err(m) = expr_scale(e, None, Some(&inv.object_type), false) {
                    err(
                        "bad_invariant",
                        format!("{loc}/{side}"),
                        format!("invariant {:?}: {m}", inv.name),
                    );
                }
            }
        }
    }
}
