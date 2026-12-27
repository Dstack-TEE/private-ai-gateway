use super::*;

fn remote() -> Value {
    json!({ "data": [
        { "id": "openai/gpt-oss-20b", "name": "GPT OSS 20B", "context_length": 131072, "supported_features": ["tools"], "is_tee": true },
        { "id": "meta/llama" }, { "id": "meta/llama" }
    ]})
}

#[test]
fn catalog_keeps_verified_entries_unchanged() {
    let catalog = Catalog::from_remote(&remote(), 1).unwrap();
    assert_eq!(catalog.models.len(), 2);
    let listed = catalog.get("openai/gpt-oss-20b").unwrap();
    assert!(listed.supports(Surface::SystemOne));
    let list = catalog.openai_list();
    assert_eq!(list["data"][1]["is_tee"], json!(true));
    assert_eq!(list["data"][1]["supported_features"], json!(["tools"]));
    assert!(Catalog::from_remote(&json!({ "data": [] }), 1).is_err());
    assert!(Catalog::from_remote(&json!({ "data": [{ "name": "no id" }] }), 1).is_err());
}

#[test]
fn output_modalities_gate_surfaces_and_agent_projections() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [
            { "id": "decisions", "output_modalities": ["decisions"] },
            { "id": "text", "output_modalities": ["text"] },
            { "id": "embed", "output_modalities": ["embeddings"] },
            { "id": "legacy" }
        ]}),
        1,
    )
    .unwrap();
    let decisions = catalog.get("decisions").unwrap();
    assert!(decisions.supports(Surface::SystemOne));
    assert!(!decisions.supports(Surface::Responses));

    let text = catalog.get("text").unwrap();
    assert!(!text.supports(Surface::SystemOne));
    assert!(text.supports(Surface::Responses));

    let legacy = catalog.get("legacy").unwrap();
    assert!(legacy.supports(Surface::SystemOne));
    assert!(legacy.supports(Surface::Responses));
    assert!(!legacy.supports(Surface::Embeddings));

    let embedding = catalog.get("embed").unwrap();
    assert!(embedding.supports(Surface::Embeddings));
    assert!(!embedding.supports(Surface::Responses));
}

#[test]
fn images_require_explicit_image_output() {
    let original = Catalog::from_remote(
        &json!({ "data": [
            { "id": "images", "output_modalities": ["image"] },
            { "id": "mixed", "output_modalities": ["text", "image"] },
            { "id": "text", "output_modalities": ["text"] },
            { "id": "legacy" },
            { "id": "empty", "output_modalities": [] },
            { "id": "malformed", "output_modalities": "image" },
            { "id": "null", "output_modalities": null }
        ]}),
        1,
    )
    .unwrap();
    for surface in [
        Surface::ChatCompletions,
        Surface::Messages,
        Surface::Responses,
    ] {
        assert!(!original.get("images").unwrap().supports(surface));
    }
    let images = original.for_surface(Surface::Images);
    let ids: Vec<_> = images.models.iter().map(CatalogModel::id).collect();
    assert_eq!(ids, ["images", "mixed"]);
    assert_eq!(Surface::Images.path(), "/v1/images/generations");
}

#[test]
fn transcriptions_require_only_transcription_output() {
    let original = Catalog::from_remote(
        &json!({ "data": [
            { "id": "audio", "input_modalities": ["audio"], "output_modalities": ["transcription"] },
            { "id": "mixed-output", "output_modalities": ["text", "transcription"] },
            { "id": "gemini", "input_modalities": ["text", "audio", "image", "video"], "output_modalities": ["text"] },
            { "id": "missing-output", "input_modalities": ["audio"] },
            { "id": "legacy" },
            { "id": "malformed-output", "output_modalities": "transcription" }
        ]}),
        1,
    )
    .unwrap();
    for surface in [
        Surface::ChatCompletions,
        Surface::Messages,
        Surface::Responses,
    ] {
        for id in ["audio", "mixed-output", "malformed-output"] {
            assert!(
                !original.get(id).unwrap().supports(surface),
                "{id}: {surface:?}"
            );
        }
        for id in ["gemini", "missing-output", "legacy"] {
            assert!(
                original.get(id).unwrap().supports(surface),
                "{id}: {surface:?}"
            );
        }
    }
    let audio = original.for_surface(Surface::AudioTranscriptions);
    let ids: Vec<_> = audio.models.iter().map(CatalogModel::id).collect();
    assert_eq!(ids, ["audio", "mixed-output"]);
}

#[test]
fn speech_rerank_and_image_edits_require_their_advertised_endpoints() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [
            { "id": "speech", "output_modalities": ["speech"], "supported_endpoints": ["/v1/audio/speech"], "pricing": { "speech": "0.000001" } },
            { "id": "speech-no-endpoint", "output_modalities": ["speech"] },
            { "id": "rerank", "output_modalities": ["rerank"], "supported_endpoints": ["/v1/rerank"] },
            { "id": "edit", "output_modalities": ["image"], "supported_endpoints": ["/v1/images/edits"] },
            { "id": "image", "output_modalities": ["image"] }
        ]}),
        1,
    )
    .unwrap();
    assert!(catalog.get("speech").unwrap().supports(Surface::Speech));
    assert!(!catalog
        .get("speech-no-endpoint")
        .unwrap()
        .supports(Surface::Speech));
    assert!(catalog.get("rerank").unwrap().supports(Surface::Rerank));
    assert!(catalog.get("edit").unwrap().supports(Surface::ImageEdits));
    assert!(!catalog.get("image").unwrap().supports(Surface::ImageEdits));
    assert_eq!(catalog.get("speech").unwrap().kind(), ModelKind::Speech);
    assert_eq!(catalog.get("rerank").unwrap().kind(), ModelKind::Rerank);
    assert_eq!(catalog.get("speech").unwrap().price("speech", 6), Some(1.0));
}

/// Recommended first, then newest, then by id; entries without a listing time
/// come last. The
/// order the service lists them in does not make a different catalog.
#[test]
fn catalog_lists_recommended_then_newest_models_first() {
    let entries = [
        json!({ "id": "b/undated" }),
        json!({ "id": "b/old", "created": 100 }),
        json!({ "id": "c/second", "created": 200, "priority": 5 }),
        json!({ "id": "c/top", "created": 50, "priority": 0 }),
        json!({ "id": "z/new", "created": 300 }),
        json!({ "id": "a/undated" }),
        json!({ "id": "a/new", "created": 300 }),
    ];
    let catalog = Catalog::from_remote(&json!({ "data": entries }), 1).unwrap();
    let ids: Vec<_> = catalog.models.iter().map(CatalogModel::id).collect();
    assert_eq!(
        ids,
        [
            "c/top",
            "c/second",
            "a/new",
            "z/new",
            "b/old",
            "a/undated",
            "b/undated"
        ]
    );
    let reversed: Vec<_> = entries.iter().rev().collect();
    assert_eq!(
        Catalog::from_remote(&json!({ "data": reversed }), 1)
            .unwrap()
            .revision,
        catalog.revision
    );
}

#[test]
fn tee_models_show_a_tee_suffix_while_ids_and_listed_entries_stay_unchanged() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [
            { "id": "openai/gpt-oss-120b", "name": "OpenAI: GPT OSS 120B", "is_tee": true },
            { "id": "phala/qwen", "name": " ", "is_tee": true },
            { "id": "plain", "name": "Plain", "is_tee": false },
            { "id": "tagged", "name": "Tagged [TEE]", "is_tee": true },
            { "id": "unmarked" }
        ]}),
        1,
    )
    .unwrap();
    let names: Vec<_> = catalog
        .models
        .iter()
        .map(|model| (model.id(), model.display_name()))
        .collect();
    assert_eq!(
        names,
        [
            ("openai/gpt-oss-120b", "OpenAI: GPT OSS 120B [TEE]"),
            ("phala/qwen", "phala/qwen [TEE]"),
            ("plain", "Plain"),
            ("tagged", "Tagged [TEE]"),
            ("unmarked", "unmarked"),
        ]
    );
    let list = catalog.openai_list();
    assert_eq!(list["data"][0]["id"], json!("openai/gpt-oss-120b"));
    assert_eq!(list["data"][0]["name"], json!("OpenAI: GPT OSS 120B"));
}

#[test]
fn removed_models_are_reported_not_replaced() {
    let before = Catalog::from_remote(&remote(), 1).unwrap();
    let after =
        Catalog::from_remote(&json!({ "data": [{ "id": "openai/gpt-oss-20b" }] }), 2).unwrap();
    assert_eq!(after.removed_since(&before), ["meta/llama"]);
    assert_ne!(after.revision, before.revision);
}

#[test]
fn malformed_optional_metadata_is_omitted() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [{
            "id": "model-a",
            "is_tee": "yes",
            "supported_features": ["tools", 4, ""],
            "pricing": {
                "prompt": "0.000002",
                "completion": -1,
                "input_cache_read": "NaN",
                "input_cache_write": 5e-8
            }
        }] }),
        1,
    )
    .unwrap();
    let model = &catalog.models[0];
    assert_eq!(model.bool_field("is_tee"), None);
    assert_eq!(model.string_array("supported_features"), ["tools"]);
    assert_eq!(model.price_per_million("prompt"), Some(2.0));
    assert_eq!(model.price_per_million("completion"), None);
    assert_eq!(model.price_per_million("input_cache_read"), None);
    // The decimal point moves in the text; floats are not multiplied.
    assert_eq!(model.price_per_million("input_cache_write"), Some(0.05));
}

#[test]
fn kind_follows_the_web_catalog_order_and_media_prices_keep_their_units() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [
            { "id": "legacy" },
            { "id": "chat", "output_modalities": ["text"] },
            { "id": "text-and-image", "output_modalities": ["text", "image"] },
            { "id": "image", "output_modalities": ["image"], "pricing": { "image_generation": "0.04" } },
            { "id": "audio", "output_modalities": ["transcription"], "pricing": { "audio_transcription": "0.0001" } },
            { "id": "embed", "output_modalities": ["embeddings", "text"] },
            { "id": "decisions", "output_modalities": ["decisions", "embeddings"] }
        ]}),
        1,
    )
    .unwrap();
    let kind = |id| catalog.get(id).unwrap().kind();
    assert_eq!(kind("legacy"), ModelKind::Chat);
    assert_eq!(kind("chat"), ModelKind::Chat);
    assert_eq!(kind("text-and-image"), ModelKind::Chat);
    assert_eq!(kind("image"), ModelKind::Image);
    assert_eq!(kind("audio"), ModelKind::Transcription);
    assert_eq!(kind("embed"), ModelKind::Embeddings);
    assert_eq!(kind("decisions"), ModelKind::Decisions);
    assert_eq!(
        catalog.get("image").unwrap().price("image_generation", 0),
        Some(0.04)
    );
    assert_eq!(
        catalog
            .get("audio")
            .unwrap()
            .price("audio_transcription", 0),
        Some(0.0001)
    );
}

#[test]
fn a_model_is_retired_from_its_deprecation_date() {
    let catalog = Catalog::from_remote(
        &json!({"data": [
            {"id": "retiring", "deprecation_date": "2026-11-20T00:00:00Z"},
            {"id": "undated"},
            {"id": "malformed", "deprecation_date": "soon"},
            {"id": "ancient", "deprecation_date": "1969-12-31T23:59:59Z"}
        ]}),
        1,
    )
    .unwrap();
    // 2026-11-20T00:00:00Z.
    let day = 1_795_132_800;
    let model = |id| catalog.get(id).unwrap();
    assert!(!model("retiring").deprecated_at(day - 1));
    assert!(model("retiring").deprecated_at(day));
    assert!(!model("undated").deprecated_at(u64::MAX));
    assert!(!model("malformed").deprecated_at(u64::MAX));
    assert_eq!(model("retiring").deprecation_date(), Some(1_795_132_800));
    assert_eq!(model("malformed").deprecation_date(), None);
    assert_eq!(model("ancient").deprecation_date(), None);
}
