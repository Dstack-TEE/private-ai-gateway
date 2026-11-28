//! Names shared by release packaging and command registration.

use std::sync::LazyLock;

use indexmap::IndexMap;
use serde::Deserialize;

pub const CLI: &str = "private-ai-proxy";

#[derive(Deserialize)]
struct Distribution {
    binaries: IndexMap<String, String>,
    aliases: Vec<String>,
}

static DISTRIBUTION: LazyLock<Distribution> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../packaging/distribution.json"))
        .expect("desktop packaging manifest is valid JSON")
});

pub fn binaries() -> impl Iterator<Item = &'static str> {
    DISTRIBUTION.binaries.keys().map(String::as_str)
}

pub fn aliases() -> impl Iterator<Item = &'static str> {
    DISTRIBUTION.aliases.iter().map(String::as_str)
}

pub fn commands() -> impl Iterator<Item = &'static str> {
    std::iter::once(CLI).chain(aliases())
}
