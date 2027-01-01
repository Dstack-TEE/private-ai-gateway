//! The verified remote catalog (`GET /v1/models` through the ACI verifier) is
//! the only source of model truth. Entries are validated and kept as the
//! service gives them, recommended first, then newest; nothing is added or
//! inferred. The display name shown in the app and agent pickers is derived from each entry and is part of the
//! catalog revision, so connected agents pick up a new name like any other
//! catalog update.

use desktop_core::contracts::ModelKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RemoteModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_length: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    ChatCompletions,
    Messages,
    Responses,
    /// System One relay surface.
    SystemOne,
    Images,
    AudioTranscriptions,
    Embeddings,
    Speech,
    Rerank,
    ImageEdits,
}

impl Surface {
    pub const ALL: [Self; 10] = [
        Self::ChatCompletions,
        Self::Messages,
        Self::Responses,
        Self::SystemOne,
        Self::Images,
        Self::AudioTranscriptions,
        Self::Embeddings,
        Self::Speech,
        Self::Rerank,
        Self::ImageEdits,
    ];

    pub const fn path(self) -> &'static str {
        match self {
            Surface::ChatCompletions => "/v1/chat/completions",
            Surface::Messages => "/v1/messages",
            Surface::Responses => "/v1/responses",
            Surface::SystemOne => "/v1/systemone",
            Surface::Images => "/v1/images/generations",
            Surface::AudioTranscriptions => "/v1/audio/transcriptions",
            Surface::Embeddings => "/v1/embeddings",
            Surface::Speech => "/v1/audio/speech",
            Surface::Rerank => "/v1/rerank",
            Surface::ImageEdits => "/v1/images/edits",
        }
    }

    // Fixed Local API allowlist. Helpers share their parent surface's scope
    // and model checks but forward their own path.
    pub(crate) const ROUTES: &'static [(&'static str, Self)] = &[
        Self::ChatCompletions.route(),
        Self::Messages.route(),
        ("/v1/messages/count_tokens", Self::Messages),
        Self::Responses.route(),
        ("/v1/responses/compact", Self::Responses),
        Self::SystemOne.route(),
        Self::Embeddings.route(),
        Self::Images.route(),
        Self::AudioTranscriptions.route(),
        Self::Speech.route(),
        Self::Rerank.route(),
        Self::ImageEdits.route(),
    ];

    const fn route(self) -> (&'static str, Self) {
        (self.path(), self)
    }

    pub(crate) fn for_path(path: &str) -> Option<Self> {
        Self::ROUTES
            .iter()
            .find_map(|&(route, surface)| (route == path).then_some(surface))
    }

    fn output_modality(self) -> &'static str {
        match self {
            Surface::SystemOne => "decisions",
            Surface::Images => "image",
            Surface::AudioTranscriptions => "transcription",
            Surface::Embeddings => "embeddings",
            Surface::Speech => "speech",
            Surface::Rerank => "rerank",
            Surface::ImageEdits => "image",
            Surface::ChatCompletions | Surface::Messages | Surface::Responses => "text",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogModel {
    pub remote: RemoteModel,
    display_name: String,
}

impl CatalogModel {
    /// Whether the model serves the surface. A listed `supported_endpoints`
    /// decides alone; without it, the output modalities do, and speech,
    /// rerank and image edits are never assumed.
    pub fn supports(&self, surface: Surface) -> bool {
        let mut endpoints = self.strings("supported_endpoints").peekable();
        if endpoints.peek().is_some() {
            // The Local API serves Messages and Responses for every chat
            // completions model, as it does without a list.
            let text = matches!(surface, Surface::Messages | Surface::Responses);
            return endpoints.any(|endpoint| {
                endpoint == surface.path() || (text && endpoint == Surface::ChatCompletions.path())
            });
        }
        self.outputs(surface.output_modality())
            && !matches!(
                surface,
                Surface::Speech | Surface::Rerank | Surface::ImageEdits
            )
            && !(matches!(
                surface,
                Surface::ChatCompletions | Surface::Messages | Surface::Responses
            ) && self.outputs("transcription"))
    }

    fn outputs(&self, modality: &str) -> bool {
        self.remote
            .extra
            .get("output_modalities")
            // Text and decisions accept legacy catalogs without modality metadata;
            // other outputs require an explicit advertisement.
            .map_or(matches!(modality, "text" | "decisions"), |modalities| {
                modalities
                    .as_array()
                    .is_some_and(|modalities| modalities.iter().any(|value| value == modality))
            })
    }

    pub fn id(&self) -> &str {
        &self.remote.id
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn bool_field(&self, name: &str) -> Option<bool> {
        self.remote.extra.get(name).and_then(Value::as_bool)
    }

    /// The model's place in the service's recommended order, lowest first.
    pub fn priority(&self) -> Option<u64> {
        self.remote.extra.get("priority")?.as_u64()
    }

    pub fn string_field(&self, name: &str) -> Option<String> {
        self.remote
            .extra
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
    }

    pub fn string_array(&self, name: &str) -> Vec<String> {
        self.strings(name).map(str::to_owned).collect()
    }

    pub(crate) fn strings(&self, name: &str) -> impl Iterator<Item = &str> + Clone {
        self.remote
            .extra
            .get(name)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    }

    /// The reasoning contract the service states for the model, if any.
    pub fn reasoning(&self) -> Option<ReasoningContract> {
        self.remote
            .extra
            .get("reasoning")?
            .as_object()
            .map(ReasoningContract::from_metadata)
    }

    /// Whether the service lists the feature or request parameter for the
    /// model.
    fn lists(&self, name: &str) -> bool {
        ["supported_features", "supported_parameters"]
            .iter()
            .any(|field| self.strings(field).any(|value| value == name))
    }

    /// Whether the model takes tool definitions, when the service lists the
    /// model's features or parameters.
    pub fn supports_tools(&self) -> Option<bool> {
        ["supported_features", "supported_parameters"]
            .iter()
            .any(|field| self.remote.extra.contains_key(*field))
            .then(|| self.lists("tools"))
    }

    /// Whether the model reasons: it lists reasoning or reasoning efforts.
    pub fn reasons(&self) -> bool {
        self.reasoning()
            .is_some_and(|reasoning| !reasoning.efforts.is_empty())
            || self.lists("reasoning")
    }

    /// When the service retires the model, in Unix seconds: its
    /// `deprecation_date`, an RFC 3339 timestamp. A date before 1970 is
    /// no date.
    pub fn deprecation_date(&self) -> Option<u64> {
        use time::{format_description::well_known::Rfc3339, OffsetDateTime};
        self.remote
            .extra
            .get("deprecation_date")?
            .as_str()
            .and_then(|date| OffsetDateTime::parse(date, &Rfc3339).ok())
            .and_then(|date| u64::try_from(date.unix_timestamp()).ok())
    }

    /// Whether the service retires the model by the given Unix time.
    pub fn deprecated_at(&self, at: u64) -> bool {
        self.deprecation_date().is_some_and(|date| date <= at)
    }

    /// What the model returns, from its output modalities in the RedPill
    /// web catalog's order (`getModelKind`): a model that outputs images
    /// and text is a chat model.
    pub fn kind(&self) -> ModelKind {
        // A catalog without modality metadata lists text models only.
        let outputs = self.strings("output_modalities");
        let lists = |modality: &str| outputs.clone().any(|listed| listed == modality);
        if lists("speech") {
            ModelKind::Speech
        } else if lists("rerank") {
            ModelKind::Rerank
        } else if lists("decisions") {
            ModelKind::Decisions
        } else if lists("embeddings") {
            ModelKind::Embeddings
        } else if lists("transcription") {
            ModelKind::Transcription
        } else if lists("image") && !lists("text") {
            ModelKind::Image
        } else {
            ModelKind::Chat
        }
    }

    /// Remote token pricing is per token. The UI presents the same validated
    /// value per one million tokens; see [`Self::price`].
    pub fn price_per_million(&self, name: &str) -> Option<f64> {
        self.price(name, 6)
    }

    /// A remote price in USD, per `10^-shift` of its unit, omitting malformed
    /// or negative fields. The decimal point is shifted in the price text
    /// instead of multiplying floats, so `0.00000005` per token becomes
    /// exactly the f64 nearest `0.05` per million. The result keeps
    /// `f64::DIGITS` significant digits, which serde_json's default parser
    /// reads back exactly for prices from 1e-8 up to 1e15 (a significand
    /// below 2^53 and a decimal exponent within ±22). A longer form can read
    /// back as a neighbouring f64, and a fresh connection would then differ
    /// from its own record.
    pub fn price(&self, name: &str, shift: i32) -> Option<f64> {
        let text = match self.remote.extra.get("pricing")?.get(name)? {
            Value::Number(value) => value.to_string(),
            Value::String(value) => value.trim().to_string(),
            _ => return None,
        };
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
            None => (text.as_str(), 0),
        };
        let price: f64 = format!("{mantissa}e{}", exponent.checked_add(shift)?)
            .parse()
            .ok()?;
        let price: f64 = format!("{price:.*e}", f64::DIGITS as usize - 1)
            .parse()
            .ok()?;
        (price.is_finite() && price >= 0.0).then_some(price)
    }
}

/// The models the service recommends lead, in its order. The rest follow
/// newest first, then by id, so pickers show what was just added and a
/// reordered list is the same catalog.
fn sort_models(models: &mut [CatalogModel]) {
    models.sort_by(|a, b| {
        let priority = |model: &CatalogModel| model.priority().unwrap_or(u64::MAX);
        let created = |model: &CatalogModel| model.remote.extra.get("created")?.as_u64();
        priority(a)
            .cmp(&priority(b))
            .then_with(|| created(b).cmp(&created(a)))
            .then_with(|| a.id().cmp(b.id()))
    });
}

/// The name people see; requests always use the unchanged `id`. `[TEE]` marks
/// models the service reports with `is_tee`, which the RedPill and Phala
/// presets set on every model. A custom ACI service may also route to
/// upstreams without a TEE, so an unmarked model gets no suffix.
fn display_name(remote: &RemoteModel) -> String {
    let name = remote
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&remote.id);
    if remote.extra.get("is_tee").and_then(Value::as_bool) == Some(true) && !name.ends_with("[TEE]")
    {
        format!("{name} [TEE]")
    } else {
        name.to_string()
    }
}

/// The efforts the service's gateway accepts, highest first.
const GATEWAY_EFFORTS: &[&str] = &["max", "xhigh", "high", "medium", "low", "minimal", "none"];

/// A model's reasoning controls as the service states them (redpill-api's
/// `ReasoningMetadata`). A model without this metadata has no stated
/// contract, and agents keep their own controls for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReasoningContract {
    /// The model always reasons, so no request turns reasoning off.
    pub mandatory: bool,
    /// The efforts an effort selector offers, highest first as the service
    /// orders them for selectors; `none` turns reasoning off. Listed
    /// `supported_efforts` are those efforts, `null` is every gateway effort,
    /// and an omitted list, empty here, means no effort choice.
    pub efforts: Vec<String>,
    /// The effort the service applies when a request names none; one of
    /// `efforts`.
    pub default_effort: Option<String>,
}

impl ReasoningContract {
    fn from_metadata(metadata: &Map<String, Value>) -> Self {
        let mandatory = metadata.get("mandatory").and_then(Value::as_bool) == Some(true);
        let efforts: Vec<String> = match metadata.get("supported_efforts") {
            Some(Value::Null) => GATEWAY_EFFORTS
                .iter()
                .filter(|effort| **effort != "none" || !mandatory)
                .map(|effort| effort.to_string())
                .collect(),
            Some(Value::Array(listed)) => GATEWAY_EFFORTS
                .iter()
                .filter(|effort| listed.iter().any(|value| value.as_str() == Some(effort)))
                .map(|effort| effort.to_string())
                .collect(),
            _ => Vec::new(),
        };
        let default_effort = metadata
            .get("default_effort")
            .and_then(Value::as_str)
            .filter(|effort| efforts.iter().any(|listed| listed == effort))
            .map(str::to_string);
        Self {
            mandatory,
            efforts,
            default_effort,
        }
    }

    /// Whether the agent's reasoning off has an effort to send.
    pub fn offers_off(&self) -> bool {
        self.efforts.iter().any(|effort| effort == "none")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub revision: String,
    pub fetched_at: u64,
    pub models: Vec<CatalogModel>,
}

impl Catalog {
    pub fn from_remote(body: &Value, fetched_at: u64) -> Result<Self, String> {
        let models = Self::models_from_remote(body)?;
        if models.is_empty() {
            return Err("the service returned no models".to_string());
        }
        Self::from_models(models, fetched_at)
    }

    /// This catalog with `extra` models it does not already list, under a
    /// revision that covers them.
    pub fn with_models(&self, extra: &[CatalogModel]) -> Result<Self, String> {
        let ids = self.ids();
        let mut models = self.models.clone();
        for model in extra {
            if !ids.contains(model.id()) {
                models.push(model.clone());
            }
        }
        sort_models(&mut models);
        Self::from_models(models, self.fetched_at)
    }

    fn from_models(models: Vec<CatalogModel>, fetched_at: u64) -> Result<Self, String> {
        let mut hasher = Sha256::new();
        for model in &models {
            let canonical = serde_json::to_vec(model).map_err(|error| error.to_string())?;
            hasher.update((canonical.len() as u64).to_be_bytes());
            hasher.update(&canonical);
        }
        let revision = hex::encode(hasher.finalize());
        Ok(Self {
            revision,
            fetched_at,
            models,
        })
    }

    pub(crate) fn models_from_remote(body: &Value) -> Result<Vec<CatalogModel>, String> {
        let data = body
            .get("data")
            .filter(|data| data.is_array())
            .ok_or_else(|| "the model list has no `data` array".to_string())?;
        let entries = Vec::<RemoteModel>::deserialize(data)
            .map_err(|error| format!("the model list is malformed: {error}"))?;
        let mut seen = HashSet::with_capacity(entries.len());
        let mut models = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.id.trim().is_empty() {
                return Err("the model list contains an entry with an empty id".to_string());
            }
            if !seen.insert(entry.id.clone()) {
                continue;
            }
            models.push(CatalogModel {
                display_name: display_name(&entry),
                remote: entry,
            });
        }
        sort_models(&mut models);
        Ok(models)
    }

    pub fn get(&self, id: &str) -> Option<&CatalogModel> {
        self.models.iter().find(|model| model.id() == id)
    }

    pub fn for_surface(&self, surface: Surface) -> Self {
        let mut catalog = self.clone();
        catalog.models.retain(|model| model.supports(surface));
        catalog
    }

    fn ids(&self) -> HashSet<&str> {
        self.models.iter().map(CatalogModel::id).collect()
    }

    pub fn removed_since(&self, previous: &Catalog) -> Vec<String> {
        let ids = self.ids();
        previous
            .models
            .iter()
            .filter(|model| !ids.contains(model.id()))
            .map(|model| model.id().to_string())
            .collect()
    }

    pub fn openai_list(&self) -> Value {
        self.openai_list_for(|_| true)
    }

    pub(crate) fn openai_list_for(&self, include: impl Fn(&CatalogModel) -> bool) -> Value {
        let data: Vec<Value> = self
            .models
            .iter()
            .filter(|model| include(model))
            .filter_map(|model| serde_json::to_value(&model.remote).ok())
            .map(|mut entry| {
                if let Some(object) = entry.as_object_mut() {
                    object
                        .entry("object")
                        .or_insert_with(|| Value::String("model".to_string()));
                }
                entry
            })
            .collect();
        let mut list = json!({ "object": "list" });
        list["data"] = Value::Array(data);
        list
    }
}

#[cfg(test)]
mod tests;
