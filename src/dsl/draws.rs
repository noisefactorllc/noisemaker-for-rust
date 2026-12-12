//! BF keyed draws use wrapping uint32 arithmetic over UTF-8 bytes. Each
//! element owns a key, so an unrelated draw cannot advance its random state.
use super::{DslCall, DslChain, DslChainElement, DslProgram, DslValue};
use crate::catalog::EffectDefinition;
use std::collections::{BTreeMap, BTreeSet};

fn mix32(value: u32) -> u32 {
    let x = value.wrapping_add(0x9e37_79b9);
    let x = (x ^ (x >> 16)).wrapping_mul(0x21f0_aaad);
    let x = (x ^ (x >> 15)).wrapping_mul(0x735a_2d97);
    x ^ (x >> 15)
}

fn fnv1a32(key: &str) -> u32 {
    key.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

pub(super) fn draw(seed: u32, key: &str) -> u32 {
    mix32(mix32(seed) ^ fnv1a32(key))
}

pub(super) fn integer(draw: u32, a: i32, b: i32) -> i32 {
    // The inclusive range can fill the entire signed word.
    let low = i64::from(a.min(b));
    let width = i64::from(a.max(b)) - low + 1;
    (low + i64::from(draw) % width) as i32
}

#[derive(Default)]
pub(super) struct Names {
    occurrences: BTreeMap<String, usize>,
    let_counts: BTreeMap<String, usize>,
    body_ids: BTreeSet<String>,
    claimed: BTreeSet<String>,
    given: BTreeSet<String>,
}

impl Names {
    pub(super) fn for_program(ast: &DslProgram) -> Self {
        let mut names = Self::default();
        for chain in &ast.chains {
            names.reserve_chain(chain);
        }
        for binding in &ast.bindings {
            names.reserve_value(&binding.value);
        }
        names
    }

    fn reserve_chain(&mut self, chain: &DslChain) {
        for element in &chain.calls {
            match element {
                DslChainElement::Call(call) => self.reserve_call(call),
                DslChainElement::Subchain(block) => {
                    for call in &block.body {
                        self.reserve_call(call);
                    }
                }
            }
        }
    }

    fn reserve_call(&mut self, call: &DslCall) {
        for arg in &call.args {
            if let (Some("_id"), DslValue::String(id)) = (arg.name.as_deref(), &arg.value) {
                self.body_ids.insert(id.clone());
            }
            self.reserve_value(&arg.value);
        }
    }

    fn reserve_value(&mut self, value: &DslValue) {
        match value {
            DslValue::Call(call) => self.reserve_call(call),
            DslValue::Chain(chain) => self.reserve_chain(chain),
            DslValue::Array { values, .. } | DslValue::Vector { values, .. } => {
                for value in values {
                    self.reserve_value(value);
                }
            }
            DslValue::Unary { argument, .. } => self.reserve_value(argument),
            DslValue::Binary { left, right, .. } => {
                self.reserve_value(left);
                self.reserve_value(right);
            }
            _ => {}
        }
    }

    pub(super) fn let_key(&mut self, name: &str) -> String {
        let n = self.let_counts.entry(name.to_owned()).or_default();
        *n += 1;
        if *n == 1 {
            format!("let:{name}")
        } else {
            format!("let:{name}#{n}")
        }
    }

    pub(super) fn occurrence(&mut self, func: &str) -> String {
        let n = self.occurrences.entry(func.to_owned()).or_default();
        *n += 1;
        format!("{func}_{n}")
    }

    pub(super) fn claim(&mut self, id: &str) -> bool {
        self.claimed.insert(id.to_owned())
    }

    pub(super) fn assign(&mut self, occurrence: &str, id: Option<&str>) -> (String, bool) {
        if let Some(id) = id.filter(|id| self.claim(id)) {
            self.given.insert(id.to_owned());
            return (id.to_owned(), false);
        }
        let mut name = occurrence.to_owned();
        while self.body_ids.contains(&name) || self.given.contains(&name) {
            name.push('\'');
        }
        let collision = name != occurrence;
        self.given.insert(name.clone());
        (name, collision)
    }
}

// The names in a draw key follow the unambiguous reverse renames in the
// migration history. Multiple sources merged into synth.noise, which keeps
// its authored name unless the migration supplies an origin.
pub(super) fn operation(def: &EffectDefinition) -> String {
    let namespace = match (def.namespace.as_str(), def.func.as_str()) {
        ("filter", "cellRefract" | "kaleido" | "refract") | ("mixer", "coalesce" | "composite") => {
            "classicNoisedeck"
        }
        (namespace, _) => namespace,
    };
    format!("{namespace}.{}", def.func)
}

pub(super) fn parameter<'a>(def: &'a EffectDefinition, name: &'a str) -> &'a str {
    let Some(aliases) = &def.param_aliases else {
        return name;
    };
    let canonical = aliases.get(name).map_or(name, String::as_str);
    // fieldTex is a compatibility alias. The BF migration history has no
    // rename for it, so either spelling draws under heightTex.
    aliases
        .iter()
        .find_map(|(from, to)| {
            (to == canonical && !(from == "fieldTex" && to == "heightTex")).then_some(from.as_str())
        })
        .unwrap_or(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyed_seed_vectors_match_the_reference_across_full_width_ranges() {
        assert_eq!(draw(5, "synth.noise@noise_1/seed/inherit"), 2245215583);
        assert_eq!(draw(5, "synth.noise/seed/inherit"), 724964060);
        assert_eq!(
            draw(
                3,
                "mixer.blendMode@blendMode_1/tex/e:synth.noise/seed/inherit"
            ),
            1702751371
        );
        assert_eq!(integer(u32::MAX, i32::MIN, i32::MAX), i32::MAX);
        assert_eq!(integer(2245215583, 100, 1), 84);
    }
}
