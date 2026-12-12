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
    let u = mix32(mix32(seed) ^ fnv1a32(key));
    #[cfg(test)]
    agreement::observe(seed, key, u);
    u
}

#[cfg(test)]
mod agreement;

pub(super) fn is_random(name: &str) -> bool {
    matches!(
        name,
        "rand" | "randInt" | "chance" | "pick" | "choices" | "randColor"
    )
}

pub(super) fn fraction(draw: u32) -> f64 {
    f64::from(draw >> 8) / 16777216.0
}

pub(super) fn chance(draw: u32, p: f64) -> bool {
    f64::from(draw) < (p * 4294967296.0).floor()
}

pub(super) fn color_component(draw: u32, field: &str) -> f64 {
    fraction(mix32(draw ^ fnv1a32(field)))
}

pub(super) fn last_args(call: &DslCall) -> impl Iterator<Item = &super::DslArgument> {
    let mut seen = BTreeSet::new();
    let mut args = call
        .args
        .iter()
        .rev()
        .filter(|arg| arg.name.as_deref().is_none_or(|name| seen.insert(name)))
        .collect::<Vec<_>>();
    args.reverse();
    args.into_iter()
}

pub(super) fn contains_random(value: &DslValue) -> bool {
    let call_draws = |call: &DslCall| {
        is_random(&call.name) || last_args(call).any(|arg| contains_random(&arg.value))
    };
    match value {
        DslValue::Call(call) => call_draws(call),
        DslValue::Chain(chain) => chain.calls.iter().any(|element| match element {
            DslChainElement::Call(call) => call_draws(call),
            DslChainElement::Subchain(block) => block.body.iter().any(call_draws),
            DslChainElement::Maybe { .. } | DslChainElement::Control(_) => true,
        }),
        DslValue::Array { values, .. } | DslValue::Vector { values, .. } => {
            values.iter().any(contains_random)
        }
        DslValue::Unary { argument, .. } => contains_random(argument),
        DslValue::Binary { left, right, .. } => contains_random(left) || contains_random(right),
        _ => false,
    }
}

pub(super) fn integer(draw: u32, a: i32, b: i32) -> i32 {
    // The inclusive range can fill the entire signed word.
    let low = i64::from(a.min(b));
    let width = i64::from(a.max(b)) - low + 1;
    (low + i64::from(draw) % width) as i32
}

#[derive(Clone, Default)]
pub(super) struct Names {
    pub(super) prefix: String,
    occurrences: BTreeMap<String, usize>,
    let_counts: BTreeMap<(bool, String), usize>,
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

    pub(super) fn for_part(part: &super::DslPart, prefix: String) -> Self {
        let mut names = Self {
            prefix,
            ..Self::default()
        };
        names.reserve_block(&part.body);
        names
    }

    fn reserve_block(&mut self, body: &[super::PartItem]) {
        for item in body {
            match item {
                super::PartItem::Let(binding) => self.reserve_value(&binding.value),
                super::PartItem::Tail(chain) | super::PartItem::Chain(chain) => {
                    self.reserve_chain(chain)
                }
            }
        }
    }

    pub(super) fn scoped(&self, key: &str) -> String {
        if self.prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{}/{key}", self.prefix)
        }
    }

    fn reserve_chain(&mut self, chain: &DslChain) {
        for element in &chain.calls {
            match element {
                DslChainElement::Call(call) => self.reserve_call(call),
                DslChainElement::Maybe { body, .. } => self.reserve_block(body),
                DslChainElement::Control(super::parse::DslControl::If(branches)) => {
                    for branch in branches {
                        self.reserve_block(&branch.body);
                    }
                }
                DslChainElement::Control(_) => {}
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

    pub(super) fn let_key(&mut self, name: &str, effect: bool) -> String {
        let base = self.scoped(&format!("let:{name}"));
        let n = self.let_counts.entry((effect, base.clone())).or_default();
        *n += 1;
        if *n == 1 { base } else { format!("{base}#{n}") }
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

// The default entry follows reverse renames. An authored origin also
// disambiguates merged operations and reconnects a split to its parent.
pub(super) fn origin<'a>(
    call: &DslCall,
    def: &'a EffectDefinition,
) -> Result<Option<&'a str>, super::DslError> {
    let Some(arg) = call
        .args
        .iter()
        .rev()
        .find(|arg| arg.name.as_deref() == Some("_drawOp"))
    else {
        return Ok(None);
    };
    if contains_random(&arg.value) {
        return Err(super::DslError::new(
            "S013: A random call cannot set _drawOp: it must be a literal string",
            &call.loc,
        ));
    }
    let DslValue::String(name) = &arg.value else {
        return Err(super::DslError::new(
            "S001: _drawOp must be a literal string naming a migrated effect op",
            &arg.loc,
        ));
    };
    if let Some((key, _)) = def
        .draw_keys
        .get_key_value(name)
        .filter(|(k, _)| k.as_str() != "default")
    {
        return Ok(Some(key));
    }
    Err(super::DslError::new(
        format!(
            "S001: _drawOp '{name}' is not a recorded migration origin for '{}.{}'",
            def.namespace, def.func
        ),
        &arg.loc,
    ))
}

pub(super) fn operation(def: &EffectDefinition, origin: Option<&str>) -> String {
    def.draw_keys.get(origin.unwrap_or("default")).map_or_else(
        || format!("{}.{}", def.namespace, def.func),
        |key| key.operation.clone(),
    )
}

pub(super) fn parameter<'a>(
    def: &'a EffectDefinition,
    name: &'a str,
    origin: Option<&str>,
) -> &'a str {
    let canonical = def
        .param_aliases
        .as_ref()
        .and_then(|aliases| aliases.get(name))
        .map_or(name, String::as_str);
    def.draw_keys
        .get(origin.unwrap_or("default"))
        .and_then(|key| key.parameters.get(canonical))
        .map_or(canonical, String::as_str)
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
