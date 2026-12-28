//! Conform models are protobuf descriptor sets: a `.proto` with the options of `proto/conform/options.proto`, and CEL
//! for guards, sets and invariants.

pub mod diag;
pub mod dot;
pub mod front;
pub mod ir;
pub mod lower;
pub mod migration;
pub mod wiring;

pub use diag::{has_errors, Diagnostic, Severity, Span};
pub use migration::{resolve_migration, MessageFields, ModelSide};

use prost_reflect::prost::{encoding, Message as _};
use prost_reflect::{DescriptorPool, DeserializeOptions, DynamicMessage, Kind, SerializeOptions};
use std::collections::BTreeMap;

use conform_core::contracts::NormalizedModel;

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("cannot decode descriptor set: {0}")]
    Decode(String),
    #[error("unknown protobuf message `{0}`")]
    UnknownMessage(String),
    #[error("invalid JSON for `{message}`: {reason}")]
    InvalidJson { message: String, reason: String },
}

#[derive(Clone)]
pub struct Descriptors {
    pool: DescriptorPool,
}

pub(crate) fn is_integer(k: Kind) -> bool {
    matches!(
        k,
        Kind::Int32 | Kind::Int64 | Kind::Sint32 | Kind::Sint64 | Kind::Sfixed32 | Kind::Sfixed64
    )
}

impl Descriptors {
    pub fn from_descriptor_set(bytes: &[u8]) -> Result<Self, ProtoError> {
        let pool = DescriptorPool::decode(bytes).map_err(|e| ProtoError::Decode(e.to_string()))?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &DescriptorPool {
        &self.pool
    }

    pub fn attribute_fields(&self) -> BTreeMap<String, Vec<String>> {
        self.pool
            .all_messages()
            .map(|m| {
                let mut f: Vec<_> = m
                    .fields()
                    .filter(|f| {
                        !f.is_list()
                            && !f.is_map()
                            && (time_kind(f).is_some()
                                || f.kind() == Kind::Bool
                                || is_integer(f.kind()))
                    })
                    .map(|f| (f.number(), f.name().to_string()))
                    .collect();
                f.sort();
                (
                    m.full_name().to_string(),
                    f.into_iter().map(|(_, n)| n).collect(),
                )
            })
            .collect()
    }

    pub fn message_fields(&self) -> BTreeMap<String, Vec<(String, String)>> {
        self.pool
            .all_messages()
            .map(|m| {
                let mut f: Vec<_> = m
                    .fields()
                    .map(|f| {
                        let kind = match f.kind() {
                            Kind::Message(d) => format!("message {}", d.full_name()),
                            Kind::Enum(d) => format!("enum {}", d.full_name()),
                            k => format!("{k:?}").to_lowercase(),
                        };
                        let ty = if f.is_map() {
                            format!("map {kind}")
                        } else if f.is_list() {
                            format!("repeated {kind}")
                        } else {
                            kind
                        };
                        (f.number(), f.name().to_string(), ty)
                    })
                    .collect();
                f.sort();
                (
                    m.full_name().to_string(),
                    f.into_iter().map(|(_, n, t)| (n, t)).collect(),
                )
            })
            .collect()
    }

    pub fn declarations(
        &self,
        roots: &[&str],
    ) -> Result<BTreeMap<String, serde_json::Value>, ProtoError> {
        let set = "google.protobuf.FileDescriptorSet";
        let desc = (self.pool.get_message_by_name(set))
            .ok_or_else(|| ProtoError::UnknownMessage(set.into()))?;
        // The pool's own types would leave out the options that are extensions.
        let bad = |e: &dyn std::fmt::Display| ProtoError::Decode(e.to_string());
        let files = DynamicMessage::decode(desc, self.pool.encode_to_vec().as_slice())
            .map_err(|e| bad(&e))?;
        let files = serde_json::to_value(&files).map_err(|e| bad(&e))?;
        let list = |v: &serde_json::Value, key: &str| {
            let items = v[key].as_array().cloned();
            items.unwrap_or_default()
        };
        let mut open: Vec<(String, serde_json::Value)> = list(&files, "file")
            .into_iter()
            .map(|f| match f["package"].as_str() {
                Some(package) => (format!(".{package}"), f),
                None => (String::new(), f),
            })
            .collect();
        let mut all = BTreeMap::new();
        while let Some((scope, d)) = open.pop() {
            for key in ["messageType", "nestedType", "enumType"] {
                for inner in list(&d, key) {
                    let name = inner["name"].as_str().unwrap_or_default();
                    open.push((format!("{scope}.{name}"), inner));
                }
            }
            all.insert(scope, d);
        }
        let mut wanted: Vec<String> = roots.iter().map(|r| format!(".{r}")).collect();
        let mut found = BTreeMap::new();
        while let Some(name) = wanted.pop() {
            let Some(d) = all.remove(&name) else {
                continue;
            };
            let fields = list(&d, "field").into_iter();
            wanted.extend(fields.filter_map(|f| f["typeName"].as_str().map(String::from)));
            found.insert(name[1..].to_string(), d);
        }
        Ok(found)
    }

    pub fn is_bool(&self, message: &str, field: &str) -> bool {
        self.pool
            .get_message_by_name(message)
            .and_then(|m| m.get_field_by_name(field))
            .is_some_and(|f| f.kind() == Kind::Bool)
    }

    pub fn encode(&self, message: &str, json: &serde_json::Value) -> Result<Vec<u8>, ProtoError> {
        let desc = (self.pool.get_message_by_name(message))
            .ok_or_else(|| ProtoError::UnknownMessage(message.to_string()))?;
        let read = DynamicMessage::deserialize(desc, json);
        let read = read.map_err(|e| ProtoError::InvalidJson {
            message: message.to_string(),
            reason: e.to_string(),
        })?;
        Ok(read.encode_to_vec())
    }

    pub fn canonical_json(
        &self,
        message: &str,
        json: &serde_json::Value,
    ) -> Result<serde_json::Value, ProtoError> {
        let desc = self
            .pool
            .get_message_by_name(message)
            .ok_or_else(|| ProtoError::UnknownMessage(message.to_string()))?;
        let bad = |e: &dyn std::fmt::Display| ProtoError::InvalidJson {
            message: message.to_string(),
            reason: e.to_string(),
        };
        let msg = DynamicMessage::deserialize_with_options(
            desc,
            json,
            &DeserializeOptions::new().deny_unknown_fields(true),
        )
        .map_err(|e| bad(&e))?;
        msg.serialize_with_options(
            serde_json::value::Serializer,
            &SerializeOptions::new()
                .skip_default_fields(false)
                .stringify_64_bit_integers(false)
                .use_proto_field_name(true),
        )
        .map_err(|e| bad(&e))
    }
}

pub(crate) fn time_kind(
    f: &prost_reflect::FieldDescriptor,
) -> Option<conform_core::contracts::TimeKind> {
    use conform_core::contracts::TimeKind;
    if f.is_list() || f.is_map() {
        return None;
    }
    match f.kind() {
        Kind::Message(m) if m.full_name() == "google.protobuf.Timestamp" => {
            Some(TimeKind::Timestamp)
        }
        Kind::Message(m) if m.full_name() == "google.protobuf.Duration" => Some(TimeKind::Duration),
        _ => None,
    }
}

/// What of a descriptor set is the model's own. `None` if it is no descriptor set. Left out are:
/// - the `source_code_info` of each file, which holds the comments and the places of everything in the text;
/// - the files that come with Conform, or an update of Conform would make every model a new one. So a released
///   option must keep its number and its meaning.
///
/// It works on the bytes, because decoding into the types of `prost` would lose the options of Conform.
fn own_part(set: &[u8]) -> Option<Vec<u8>> {
    const FILE: u32 = 1;
    const NAME: u32 = 1;
    const SOURCE_CODE_INFO: u32 = 9;
    let mut out = vec![];
    for (tag, whole, file) in fields(set)? {
        if tag != FILE {
            out.extend(whole);
            continue;
        }
        let file = fields(file)?;
        let name = file.iter().find(|(tag, ..)| *tag == NAME);
        if name.is_some_and(|(.., name)| comes_with_conform(name)) {
            continue;
        }
        let kept: Vec<u8> = (file.into_iter())
            .filter(|(tag, ..)| *tag != SOURCE_CODE_INFO)
            .flat_map(|(_, whole, _)| whole)
            .copied()
            .collect();
        encoding::bytes::encode(FILE, &kept, &mut out);
    }
    Some(out)
}

fn comes_with_conform(file: &[u8]) -> bool {
    file == b"conform/options.proto"
        || file == b"buf/validate/validate.proto"
        || file.starts_with(b"google/protobuf/")
}

/// A field of an encoded message: its number, all its bytes, and its content if it has a length.
type Field<'a> = (u32, &'a [u8], &'a [u8]);

fn fields(mut message: &[u8]) -> Option<Vec<Field<'_>>> {
    let mut out = vec![];
    while !message.is_empty() {
        let start = message;
        let (tag, wire) = encoding::decode_key(&mut message).ok()?;
        let mut content = message;
        encoding::skip_field(wire, tag, &mut message, Default::default()).ok()?;
        if wire == encoding::WireType::LengthDelimited {
            encoding::decode_varint(&mut content).ok()?;
        }
        let end = content.len() - message.len();
        out.push((tag, &start[..start.len() - message.len()], &content[..end]));
    }
    Some(out)
}

/// The hash that names a model. Comments, blank lines, indentation and the files that come with Conform do not count;
/// everything else does.
pub fn model_hash(descriptor_set: &[u8], cel_json: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"conform-model-v3\0");
    let set = own_part(descriptor_set).unwrap_or_else(|| descriptor_set.to_vec());
    // Length prefixes keep the split between the two files unambiguous.
    h.update((set.len() as u64).to_le_bytes());
    h.update(&set);
    h.update((cel_json.len() as u64).to_le_bytes());
    h.update(cel_json);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Result of analyzing a model.
pub struct Analysis {
    /// The net, also of a model with errors if they leave nothing out of it. Only `diagnostics` says whether there are any.
    pub ir: Option<ir::Ir>,
    pub diagnostics: Vec<Diagnostic>,
    pub files: Vec<String>,
}

impl Analysis {
    pub fn has_errors(&self) -> bool {
        has_errors(&self.diagnostics)
    }
}

pub struct Compiled {
    pub ir: ir::Ir,
    pub model: NormalizedModel,
    pub diagnostics: Vec<Diagnostic>,
    pub files: Vec<String>,
}

pub(crate) fn lowered(a: Analysis) -> Result<Compiled, Box<Analysis>> {
    if a.has_errors() {
        return Err(Box::new(a));
    }
    let ir = a.ir.expect("no errors implies IR");
    let endless = ir.types.iter().filter(|t| t.terminal.is_empty());
    let endless: Vec<Diagnostic> = endless
        .map(|t| {
            Diagnostic::error(
                "no_terminal_state",
                t.span,
                format!(
                    "{0} has no terminal state, so no run that has a {0} can end",
                    t.name
                ),
            )
            .hint("write [(conform.state).terminal = true] after each state in which its life ends")
        })
        .collect();
    if !endless.is_empty() {
        return Err(Box::new(Analysis {
            ir: Some(ir),
            diagnostics: endless,
            files: a.files,
        }));
    }
    let model = lower::lower(&ir);
    if let Err(e) = model.validate() {
        // Backstop: the checks above should make this unreachable.
        let diags = e
            .diagnostics()
            .iter()
            .map(|d| {
                Diagnostic::error(
                    "invalid_model",
                    ir.span,
                    format!("{}: {}", d.location, d.message),
                )
            })
            .collect();
        return Err(Box::new(Analysis {
            ir: None,
            diagnostics: diags,
            files: a.files,
        }));
    }
    Ok(Compiled {
        ir,
        model,
        diagnostics: a.diagnostics,
        files: a.files,
    })
}
