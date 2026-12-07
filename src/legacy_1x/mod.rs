//! Immutable content-addressed legacy 1.x shader editions.
//!
//! Deliberately isolated from `crate::generated`: resolving any `shaders 1*`
//! pragma reads only the pinned 1.x release trees bundled here and fails closed
//! for unbundled editions.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::catalog::{EffectCatalog, EffectDefinition, Provenance, ShaderBundle, ShaderProgram};

const EDITIONS_JSON: &str = include_str!("editions.json");
const CATALOG_JSON: &str = include_str!("catalog.json");
const SHADERS_JSON: &str = include_str!("shaders.json");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditionsManifest {
    line_map: BTreeMap<String, String>,
    editions: BTreeMap<String, EditionRecord>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditionRecord {
    version: String,
    tag: String,
    revision: String,
    content_digest: String,
    effects: BTreeMap<String, String>,
    programs: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct LegacyEdition {
    pub version: String,
    pub tag: String,
    pub revision: String,
    pub content_digest: String,
    pub catalog: EffectCatalog,
    pub shaders: ShaderBundle,
}

struct LegacyStore {
    line_map: BTreeMap<String, String>,
    editions: BTreeMap<String, LegacyEdition>,
}

static STORE: OnceLock<Result<LegacyStore, String>> = OnceLock::new();

fn load_store() -> Result<&'static LegacyStore, String> {
    STORE
        .get_or_init(|| {
            let manifest: EditionsManifest = serde_json::from_str(EDITIONS_JSON)
                .map_err(|e| format!("legacy 1.x editions.json is invalid: {e}"))?;
            let catalog_pool: BTreeMap<String, EffectDefinition> =
                serde_json::from_str(CATALOG_JSON)
                    .map_err(|e| format!("legacy 1.x catalog.json is invalid: {e}"))?;
            let shader_pool: BTreeMap<String, ShaderProgram> = serde_json::from_str(SHADERS_JSON)
                .map_err(|e| format!("legacy 1.x shaders.json is invalid: {e}"))?;

            let mut editions = BTreeMap::new();
            for (version_key, record) in manifest.editions {
                let mut effects = BTreeMap::new();
                for (effect_id, def_key) in record.effects {
                    let definition = catalog_pool.get(&def_key).ok_or_else(|| {
                        format!(
                            "legacy 1.x edition {version_key} references missing definition {def_key} for {effect_id}"
                        )
                    })?;
                    effects.insert(effect_id, definition.clone());
                }
                let mut programs = BTreeMap::new();
                for (prog_key, ir_key) in record.programs {
                    let program = shader_pool.get(&ir_key).ok_or_else(|| {
                        format!(
                            "legacy 1.x edition {version_key} references missing program {ir_key} for {prog_key}"
                        )
                    })?;
                    programs.insert(prog_key, program.clone());
                }
                let provenance = Provenance {
                    source: "legacy-1x".into(),
                    version: record.version.clone(),
                    base: record.revision.clone(),
                    lock_source: record.tag.clone(),
                    lock_version: record.content_digest.clone(),
                };
                let catalog = EffectCatalog {
                    provenance: provenance.clone(),
                    excluded_effects: Vec::new(),
                    effects,
                };
                let shaders = ShaderBundle {
                    provenance,
                    programs,
                };
                editions.insert(
                    version_key,
                    LegacyEdition {
                        version: record.version,
                        tag: record.tag,
                        revision: record.revision,
                        content_digest: record.content_digest,
                        catalog,
                        shaders,
                    },
                );
            }
            Ok(LegacyStore {
                line_map: manifest.line_map,
                editions,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn resolve_edition_key(requested: &str) -> Result<&'static str, String> {
    let store = load_store()?;
    let mapped = store
        .line_map
        .get(requested)
        .ok_or_else(|| format!("Legacy shader edition {requested:?} is not bundled"))?;
    let edition = store.editions.get(mapped).ok_or_else(|| {
        format!("Legacy shader edition {requested:?} mapped to missing release {mapped:?}")
    })?;
    Ok(edition.version.as_str())
}

pub fn edition(requested: &str) -> Result<&'static LegacyEdition, String> {
    let store = load_store()?;
    let mapped = store
        .line_map
        .get(requested)
        .ok_or_else(|| format!("Legacy shader edition {requested:?} is not bundled"))?;
    store.editions.get(mapped).ok_or_else(|| {
        format!("Legacy shader edition {requested:?} mapped to missing release {mapped:?}")
    })
}

pub fn available_editions() -> Result<Vec<&'static str>, String> {
    let store = load_store()?;
    Ok(store.editions.keys().map(String::as_str).collect())
}
