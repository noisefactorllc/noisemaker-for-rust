//! Expand part uses in the caller's chain. Each invocation has its own
//! declaration order, local names and seed, with arguments read at the call.
use super::{
    Binding, CompileScope, CompiledChain, DslBinding, DslCall, DslChain, DslChainElement,
    DslDiagnostic, DslError, DslValue, Evaluated, Location, compile_chain, declare_binding, draws,
    evaluate_value, is_valid_element_id, local_seed,
};
use crate::dsl::{DslPart, PartItem};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Parts {
    definitions: BTreeMap<String, DslPart>,
    stack: Vec<Instance>,
    pub(super) statement: usize,
}

struct Instance {
    name: String,
    use_name: String,
    overrides: BTreeMap<String, Binding>,
    has_id: bool,
    seed: Option<u32>,
    names: draws::Names,
    bindings: BTreeMap<String, Binding>,
    seen_ids: BTreeSet<String>,
}

impl Parts {
    pub(super) fn new(parts: &[DslPart]) -> Result<Self, DslError> {
        let mut result = Self::default();
        for part in parts {
            if result
                .definitions
                .insert(part.name.clone(), part.clone())
                .is_some()
            {
                return Err(DslError::new(
                    format!("S012: part '{}' is declared twice", part.name),
                    &part.loc,
                ));
            }
            for item in &part.body {
                if let PartItem::Let(binding) = item {
                    if binding.name.starts_with('_') {
                        return Err(DslError::new(
                            format!(
                                "S012: part '{}': a let name may not start with '_': '{}'",
                                part.name, binding.name
                            ),
                            &binding.loc,
                        ));
                    }
                }
            }
        }
        Ok(result)
    }

    pub(super) fn id_scope(&self) -> Option<String> {
        if self.stack.is_empty() {
            None
        } else {
            Some(
                self.stack
                    .iter()
                    .map(|frame| frame.use_name.as_str())
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        }
    }

    pub(super) fn check_id(&self, call: &DslCall) -> Result<(), DslError> {
        if self.stack.iter().any(|frame| !frame.has_id)
            && call.args.iter().any(|a| a.name.as_deref() == Some("_id"))
            && !matches!(call.name.as_str(), "read" | "write" | "read3d" | "write3d")
        {
            return Err(DslError::new(
                format!(
                    "S001: an _id: inside a part needs an _id: on every use of that part: '{}'",
                    call.name
                ),
                &call.loc,
            ));
        }
        Ok(())
    }

    fn lookup(&self, name: &str, call: &DslCall) -> Result<&DslPart, DslError> {
        let part = self
            .definitions
            .get(name)
            .ok_or_else(|| DslError::new(format!("S012: No part named '{name}'"), &call.loc))?;
        if part.plan_index > self.statement {
            return Err(DslError::new(
                format!("S012: part '{name}' is used before it is declared"),
                &call.loc,
            ));
        }
        for arg in &call.args {
            let Some(field) = &arg.name else {
                continue;
            };
            if !field.starts_with('_')
                && !part
                    .body
                    .iter()
                    .any(|item| matches!(item,PartItem::Let(binding) if &binding.name==field))
            {
                return Err(DslError::new(
                    format!("S012: part '{name}' has no let '{field}'"),
                    &call.loc,
                ));
            }
        }
        Ok(part)
    }
}

pub(super) fn use_target(call: &DslCall) -> Option<&DslValue> {
    let mut targets = call.args.iter().filter(|a| a.name.is_none());
    let target = targets.next()?;
    targets.next().is_none().then_some(&target.value)
}

fn enter(call: &DslCall, scope: &mut CompileScope) -> Result<DslPart, DslError> {
    let error = |message: &str| DslError::new(format!("S012: {message}"), &call.loc);
    let field = |key: &str| {
        call.args
            .iter()
            .rev()
            .find(|a| a.name.as_deref() == Some(key))
            .map(|a| &a.value)
    };
    let id = match field("_id") {
        None => None,
        Some(DslValue::String(value)) if is_valid_element_id(value) => Some(value.as_str()),
        _ => {
            return Err(DslError::new(
                "S001: _id: takes a string literal of letters, digits and '_' that starts with a letter",
                &call.loc,
            ));
        }
    };
    let occurrence = scope.names.occurrence("use");
    let (name, collision) = scope.names.assign(&occurrence, id);
    if collision {
        scope.diagnostics.push(DslDiagnostic {
            code: "S014".into(),
            severity: "warning".into(),
            loc: call.loc.clone(),
            message: format!(
                "'{occurrence}' is another element's _id:, so this element draws as '{name}'"
            ),
        });
    }
    let use_key = scope.names.scoped(&format!("use@{name}"));
    let Some(target) = use_target(call) else {
        return Err(error(
            "use() takes one part, and its other arguments by name",
        ));
    };
    let target = match target {
        DslValue::Identifier { name, .. } => name.as_str(),
        DslValue::Call(pick) if pick.name == "pick" => {
            let mut choices = Vec::new();
            let mut seed = None;
            for arg in &pick.args {
                match (&arg.name, &arg.value) {
                    (None, DslValue::Identifier { name, .. }) => {
                        scope.parts.lookup(name, call)?;
                        choices.push(name.as_str());
                    }
                    (Some(field), DslValue::Number(n))
                        if field == "seed"
                            && n.fract() == 0.0
                            && (0.0..=f64::from(u32::MAX)).contains(n) =>
                    {
                        seed = Some(*n as u32)
                    }
                    _ => return Err(error("use(pick(...)) takes part names")),
                }
            }
            if choices.is_empty() {
                return Err(error("pick() needs at least one value"));
            }
            let u = match seed {
                Some(seed) => draws::draw(seed, "pin"),
                None => draws::draw(scope.seed.unwrap_or_default(), &format!("{use_key}/part")),
            };
            choices[u as usize % choices.len()]
        }
        _ => return Err(error("use() takes a part name, or pick() of part names")),
    };
    let part = scope.parts.lookup(target, call)?.clone();
    if scope.parts.stack.iter().any(|f| f.name == target) {
        return Err(error(&format!("part nesting is circular: {target}")));
    }
    let seed = field("_seed")
        .map(|value| {
            if draws::contains_random(value) {
                return Err(DslError::new(
                    "S013: A random call cannot set _seed: it must be a literal",
                    &call.loc,
                ));
            }
            local_seed(value)
                .filter(|n| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(n))
                .map(|n| n as u32)
                .ok_or_else(|| error("_seed must be a whole number from 0 to 4294967295"))
        })
        .transpose()?;
    let mut overrides = BTreeMap::new();
    for arg in call.args.iter().rev() {
        let Some(key) = &arg.name else {
            continue;
        };
        if key.starts_with('_') || overrides.contains_key(key) {
            continue;
        }
        if let DslValue::Identifier { name, .. } = &arg.value {
            if let Some(binding @ (Binding::Partial(_) | Binding::Alias(_) | Binding::Chain(_))) =
                scope.bindings.get(name)
            {
                overrides.insert(key.clone(), binding.clone());
                continue;
            }
        }
        let mut marked = arg.value.clone();
        super::mark_let_ids_value(&mut marked, &mut scope.next_let_id_origin);
        if let DslValue::Chain(chain) = &marked {
            let held = super::held::chain(chain, scope, None)?;
            overrides.insert(key.clone(), held);
            continue;
        }
        let draw_key = format!("{use_key}/arg:{key}");
        let previous = scope.value_key.replace(draw_key.clone());
        let value = evaluate_value(&marked, scope, 0, &[]);
        scope.value_key = previous;
        overrides.insert(
            key.clone(),
            Binding::Value {
                expr: marked,
                resolved: true,
                value: Some(value?),
                key: draw_key,
                seed: scope.seed,
            },
        );
    }
    let prefix = if seed.is_some() {
        format!("part:{target}")
    } else {
        use_key
    };
    let local_names = draws::Names::for_part(&part, prefix);
    scope.parts.stack.push(Instance {
        name: target.into(),
        use_name: name,
        overrides,
        has_id: id.is_some(),
        seed: scope.seed,
        names: std::mem::replace(&mut scope.names, local_names),
        seen_ids: std::mem::take(&mut scope.seen_ids),
        bindings: scope.bindings.clone(),
    });
    scope.seed = seed.or(scope.seed);
    Ok(part)
}

fn leave(scope: &mut CompileScope) {
    let outer = scope.parts.stack.pop().expect("balanced part expansion");
    scope.seed = outer.seed;
    scope.names = outer.names;
    scope.seen_ids = outer.seen_ids;
    scope.bindings = outer.bindings;
}

fn declare(binding: &DslBinding, scope: &mut CompileScope) -> Result<(), DslError> {
    if let Some(value) = scope
        .parts
        .stack
        .last()
        .and_then(|f| f.overrides.get(&binding.name))
        .cloned()
    {
        // The original declaration still draws. An effect supplied in its
        // place uses the declaration's slot without advancing the body again.
        let original = matches!(value, Binding::Chain(_)).then(|| scope.names.clone());
        declare_binding(binding, scope)?;
        let declared = original.map(|before| std::mem::replace(&mut scope.names, before));
        let value = super::held::override_binding(&binding.name, value, scope)?;
        if let Some(names) = declared {
            scope.names = names;
        }
        scope.bindings.insert(binding.name.clone(), value);
        Ok(())
    } else {
        declare_binding(binding, scope)
    }
}

// Both paths compile, so an untaken block still advances occurrence names.
fn begin_maybe(
    probability: &DslValue,
    loc: &Location,
    scope: &mut CompileScope,
) -> Result<(String, bool), DslError> {
    let key = scope.names.occurrence("maybe");
    let prefix = scope.names.scoped(&key);
    let old_key = scope.value_key.replace(format!("{prefix}/p"));
    let value = evaluate_value(probability, scope, 0, &[]);
    scope.value_key = old_key;
    let p = match value? {
        Evaluated::Number(p) if (0.0..=1.0).contains(&p) => p,
        _ => {
            return Err(DslError::new(
                "S012: maybe(p): the probability must be a number between 0 and 1",
                loc,
            ));
        }
    };
    let u = draws::draw(scope.seed.unwrap_or_default(), &format!("{prefix}/decide"));
    let taken = draws::chance(u, p);
    Ok((std::mem::replace(&mut scope.names.prefix, prefix), taken))
}

fn writes(chain: &DslChain) -> bool {
    matches!(chain.calls.last(), Some(DslChainElement::Call(call)) if matches!(call.name.as_str(), "write" | "write3d"))
}

pub(super) fn statement(
    chain: &DslChain,
    scope: &mut CompileScope,
    chains: &mut Vec<CompiledChain>,
) -> Result<(), DslError> {
    if let [DslChainElement::Control(control)] = chain.calls.as_slice() {
        return compile_control(control, scope);
    }
    if let [
        DslChainElement::Maybe {
            probability,
            body,
            loc,
        },
    ] = chain.calls.as_slice()
    {
        let (outer, taken) = begin_maybe(probability, loc, scope)?;
        let length = chains.len();
        let mut shadowed = BTreeMap::new();
        let seen = scope.seen_ids.clone();
        for item in body {
            match item {
                PartItem::Let(binding) => {
                    shadowed
                        .entry(binding.name.clone())
                        .or_insert_with(|| scope.bindings.get(&binding.name).cloned());
                    declare_binding(binding, scope)?;
                }
                PartItem::Chain(chain) => statement(chain, scope, chains)?,
                PartItem::Tail(chain) => {
                    return Err(DslError::new(
                        "S005: A maybe tail must continue a chain",
                        &chain.loc,
                    ));
                }
            }
        }
        for (name, binding) in shadowed {
            if let Some(original) = binding {
                scope.bindings.insert(name, original);
            } else {
                scope.bindings.remove(&name);
            }
        }
        scope.names.prefix = outer;
        if !taken {
            chains.truncate(length);
            scope.seen_ids = seen;
        }
        return Ok(());
    }
    if let [DslChainElement::Call(call)] = chain.calls.as_slice() {
        if call.name == "use" {
            let part = enter(call, scope)?;
            for item in &part.body {
                match item {
                    PartItem::Let(binding) => declare(binding, scope)?,
                    PartItem::Chain(chain)
                        if writes(chain)
                            || matches!(
                                chain.calls.as_slice(),
                                [DslChainElement::Maybe { .. } | DslChainElement::Control(_)]
                            ) =>
                    {
                        statement(chain, scope, chains)?
                    }
                    _ => {
                        return Err(DslError::new(
                            format!(
                                "S005: part '{}' continues a chain; use it in a chain",
                                part.name
                            ),
                            &call.loc,
                        ));
                    }
                }
            }
            leave(scope);
            return Ok(());
        }
    }
    chains.push(compile_chain(chain, scope, false)?);
    Ok(())
}

// The authority validates the branches and draws their values in source
// order. Its renderer rejects control flow before executing any chains.
fn compile_control(
    control: &crate::dsl::parse::DslControl,
    scope: &mut CompileScope,
) -> Result<(), DslError> {
    use crate::dsl::parse::DslControl;
    scope.control_flow.push(match control {
        DslControl::If(_) => "if",
        DslControl::Return(_) => "return",
        DslControl::Break => "break",
        DslControl::Continue => "continue",
    });
    let DslControl::If(branches) = control else {
        return Ok(());
    };
    let occurrence = scope.names.occurrence("if");
    let key = scope.names.scoped(&occurrence);
    for (index, branch) in branches.iter().enumerate() {
        if let Some(condition) = &branch.condition {
            if draws::contains_random(condition) {
                let old = scope.value_key.replace(format!("{key}/cond{index}"));
                let expr = match condition {
                    DslValue::Unary {
                        operator, argument, ..
                    } if operator == "+" => argument.as_ref(),
                    _ => condition,
                };
                let result = evaluate_value(expr, scope, 0, &[]);
                scope.value_key = old;
                result?;
            }
        }
        let old = std::mem::replace(&mut scope.names.prefix, format!("{key}/b{index}"));
        let bindings = scope.bindings.clone();
        let mut validated = Vec::new();
        for item in &branch.body {
            match item {
                PartItem::Let(binding) => declare_binding(binding, scope)?,
                PartItem::Chain(chain) => statement(chain, scope, &mut validated)?,
                PartItem::Tail(chain) => {
                    return Err(DslError::new(
                        "S005: A tail must continue a chain",
                        &chain.loc,
                    ));
                }
            }
        }
        scope.bindings = bindings;
        scope.names.prefix = old;
    }
    Ok(())
}

enum Item {
    Call(DslCall),
    Let(DslBinding),
    End,
    Maybe(Box<DslValue>, Vec<PartItem>, Location),
    EndMaybe(String),
}

pub(super) enum Event {
    Call(DslCall),
    BeginMaybe(bool),
    EndMaybe,
}

pub(super) struct Calls(Vec<Item>);
impl Calls {
    pub(super) fn new(chain: &DslChain) -> Self {
        let mut stream = Self(Vec::new());
        stream.push(chain);
        stream
    }

    fn push(&mut self, chain: &DslChain) {
        for element in chain.calls.iter().rev() {
            match element {
                DslChainElement::Control(_) => unreachable!("control flow is a statement"),
                DslChainElement::Maybe {
                    probability,
                    body,
                    loc,
                } => self
                    .0
                    .push(Item::Maybe(probability.clone(), body.clone(), loc.clone())),
                DslChainElement::Call(call) => self.0.push(Item::Call(call.clone())),
                DslChainElement::Subchain(sub) => self
                    .0
                    .extend(sub.body.iter().rev().cloned().map(Item::Call)),
            }
        }
    }

    pub(super) fn next(&mut self, scope: &mut CompileScope) -> Result<Option<Event>, DslError> {
        while let Some(item) = self.0.pop() {
            match item {
                Item::End => leave(scope),
                Item::Maybe(probability, body, loc) => {
                    let (outer, taken) = begin_maybe(&probability, &loc, scope)?;
                    self.0.push(Item::EndMaybe(outer));
                    for item in body.into_iter().rev() {
                        let PartItem::Tail(chain) = item else {
                            return Err(DslError::new(
                                "S005: Expected a chain tail in maybe",
                                &loc,
                            ));
                        };
                        self.push(&chain);
                    }
                    return Ok(Some(Event::BeginMaybe(taken)));
                }
                Item::EndMaybe(outer) => {
                    scope.names.prefix = outer;
                    return Ok(Some(Event::EndMaybe));
                }
                Item::Let(binding) => declare(&binding, scope)?,
                Item::Call(call) if call.name == "use" => {
                    let part = enter(&call, scope)?;
                    self.0.push(Item::End);
                    for item in part.body.into_iter().rev() {
                        match item {
                            PartItem::Let(binding) => self.0.push(Item::Let(binding)),
                            PartItem::Chain(chain)
                                if writes(&chain)
                                    || matches!(
                                        chain.calls.as_slice(),
                                        [DslChainElement::Control(_)]
                                    ) =>
                            {
                                return Err(DslError::new(
                                    format!(
                                        "S005: part '{}' holds statements; use it on its own, as use({})",
                                        part.name, part.name
                                    ),
                                    &call.loc,
                                ));
                            }
                            PartItem::Tail(chain) | PartItem::Chain(chain) => self.push(&chain),
                        }
                    }
                }
                Item::Call(call) => return Ok(Some(Event::Call(call))),
            }
        }
        Ok(None)
    }
}
