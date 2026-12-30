mod held;
mod parts;
mod random;

use std::collections::{BTreeMap, BTreeSet};

use super::{DslChainElement, draws};
use serde_json::Value as JsonValue;

use super::{
    DslArgument, DslBinding, DslCall, DslChain, DslError, DslProgram, DslValue, Location,
    ShadersPragma, SurfaceRef, parse_dsl,
};
use crate::ParamValue;
use crate::automation::{AutomationField, AutomationValue};
use crate::catalog::{EffectCatalog, EffectDefinition, ParameterSpec, effect_catalog};
use crate::param::{
    DISCRETE_INT_LIMIT, VectorComponent, coerce_discrete_int, resolve_string_choice,
    validate_parameter_number, validate_parameter_vector,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceBinding {
    Surface(String),
    Current,
}

// A chain argument (`tex: solid(color: #f00)`) compiles to its own chain that
// writes a hidden surface. The consuming step carries it in `inline_chains`,
// and the renderer runs it before the step, as upstream's validator compiles
// the chain into temporary steps ahead of the consuming effect.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineChain {
    pub surface: String,
    pub chain: CompiledChain,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RenderStep {
    Read {
        surface: String,
        loc: Location,
    },
    Effect {
        effect_id: String,
        params: BTreeMap<String, ParamValue>,
        surface_params: BTreeMap<String, SurfaceBinding>,
        explicit_params: Vec<String>,
        inherited_seeds: Vec<String>,
        inline_chains: Vec<InlineChain>,
        element_id: Option<String>,
        step_index: Option<usize>,
        state_key: Option<String>,
        media_texture_id: Option<String>,
        inline_starter: bool,
        loc: Location,
    },
    Write {
        surface: String,
        loc: Location,
    },
    // Built-in volume I/O (upstream `_write3d` and `_read3d`). write3d stores
    // the current volume and geometry under the two names and passes the chain
    // through; read3d starts a chain from them.
    Read3d {
        volume: String,
        geometry: String,
        loc: Location,
    },
    Write3d {
        volume: String,
        geometry: String,
        loc: Location,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledChain {
    pub steps: Vec<RenderStep>,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DslDiagnostic {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaStep {
    pub step_index: usize,
    pub op: String,
    pub texture_id: String,
    pub external_texture: String,
    pub state_key: Option<String>,
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementKey {
    pub op: String,
    pub key: String,
    pub media_texture_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderPlan {
    pub control_flow: Vec<&'static str>,
    pub search: Vec<String>,
    pub shaders: Option<ShadersPragma>,
    pub edition: Option<String>,
    pub diagnostics: Vec<DslDiagnostic>,
    pub chains: Vec<CompiledChain>,
    pub element_keys: BTreeMap<String, ElementKey>,
    pub media_steps: Vec<MediaStep>,
    pub render_surface: String,
    pub ast: DslProgram,
}

#[must_use]
pub fn state_key_for_step(
    step_index: usize,
    element_id: Option<&str>,
    effect_id: Option<&str>,
) -> String {
    match element_id {
        Some(id) if !id.is_empty() => match effect_id {
            Some(eid) if !eid.is_empty() => format!("id_{id}@{}", eid.replace('/', ".")),
            _ => format!("id_{id}"),
        },
        _ => format!("node_{step_index}"),
    }
}

fn is_valid_element_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Clone, Debug)]
enum Evaluated {
    Function(Box<super::ScalarExpression>),
    State(super::StateParameter),
    // A `midi()`/`audio()` value call: unsupported in CPU ports, warned about
    // and ignored. Parameter consumers keep their declared default, matching
    // upstream's undefined-argument skip.
    Undefined,
    Number(f64),
    String(String),
    Identifier(String),
    DefaultString(String),
    Bool(bool),
    Array(Vec<Evaluated>),
    // A `vecN(...)` constructor, kept distinct from an array literal so a
    // vector parameter can accept an `osc(...)` component and a color
    // parameter reports each component the way upstream's validator does.
    Vector {
        width: usize,
        values: Vec<Evaluated>,
    },
    Surface(SurfaceRef),
    Automation(AutomationValue),
}

#[derive(Clone, Debug)]
struct ResolvedArgument {
    name: Option<String>,
    value: Evaluated,
    from_enum_identifier: bool,
    loc: Location,
}

// A `let` partial keeps its call unresolved. Its arguments resolve where it is
// called, as upstream's validator substitutes a symbol at each use.
#[derive(Clone, Debug)]
struct Partial {
    call: DslCall,
    key: Option<PartialKey>,
    saved: std::rc::Rc<held::Captures>,
}

#[derive(Clone, Debug)]
struct PartialKey {
    prefix: String,
    own_name: String,
}

impl PartialKey {
    fn at_call(self, call: &DslCall, scope: &mut CompileScope) -> String {
        // Only an ID written on this invocation can replace the binding's
        // name. An ID already claimed by another element has no effect.
        let mut name = self.own_name.clone();
        if let Some(id) = element_id(call).filter(|id| scope.names.claim(id)) {
            name = id.to_owned();
            if name == self.own_name {
                name.push('\'');
                scope.diagnostics.push(DslDiagnostic {
                    severity:"warning".into(), code:"S014".into(),
                    message:format!("'{id}' is the let's own name for an element, so this element draws as '{name}'"),
                    loc:call.loc.clone(),
                });
            }
        }
        format!("{}@{name}", self.prefix)
    }
}

#[derive(Clone, Debug)]
enum Binding {
    // A value binding resolves lazily at its first use: statement order
    // (upstream 9cc041d0) makes a chain see only the lets declared at or
    // before its own statement index, so a name declared by a later let stays
    // pending until its let declares. A bare identifier value must name
    // something resolvable at declaration, as upstream's declareVar requires.
    Value {
        expr: DslValue,
        key: String,
        seed: Option<u32>,
        resolved: bool,
        value: Option<Evaluated>,
    },
    // Upstream `let x = noise` makes `x` an alias of the effect function, and
    // `let y = x` copies a partial or an alias.
    Alias(String),
    Partial(Partial),
    Chain(held::Chain),
}

// The `let` bindings of a program, plus the compiler of chain arguments.
struct CompileScope {
    // Hex colors and bracket literals share an array node in the parser.
    color_offsets: BTreeSet<usize>,
    control_flow: Vec<&'static str>,
    catalog: &'static EffectCatalog,
    seed: Option<u32>,
    names: draws::Names,
    parts: parts::Parts,
    expanding: BTreeSet<String>,
    // Source index of each chain argument whose expansion is open, while its
    // arguments resolve. The same argument node reopened here is a cycle; a
    // saved chain used again after its own expansion closed is not.
    open_chains: Vec<usize>,
    // Binding whose arguments are resolving. Names a cycle the guard finds on
    // a reopened argument, since that argument belongs to this expansion.
    expanding_names: Vec<String>,
    saved: Vec<std::rc::Rc<held::Captures>>,
    value_key: Option<String>,
    search: Vec<String>,
    legacy_1x: bool,
    bindings: BTreeMap<String, Binding>,
    seen_ids: BTreeSet<String>,
    next_let_id_origin: usize,
    taken_let_ids: BTreeSet<usize>,
    diagnostics: Vec<DslDiagnostic>,
    // Chain arguments of the call whose arguments are resolving. `None` outside
    // chain compilation, where a chain is not a usable value.
    pending: Option<Vec<InlineChain>>,
    inline_count: usize,
    // Names of the program's lets that a later statement declares. Reading one
    // before its let reports S003, as upstream's validator does.
    pending_names: Option<BTreeSet<String>>,
}

impl CompileScope {
    fn compile_inline_chain(&mut self, chain: &DslChain) -> Result<Evaluated, DslError> {
        // A chain argument that is still open cannot be its own argument. The
        // guard watches the source node, so it pops as soon as that argument
        // closes and does not refuse a later reuse of the same saved binding.
        if self.open_chains.contains(&chain.loc.index) {
            let name = self.expanding_names.last().cloned().unwrap_or_else(|| {
                chain
                    .calls
                    .iter()
                    .rev()
                    .find_map(|element| match element {
                        DslChainElement::Call(call) => Some(call.name.clone()),
                        _ => None,
                    })
                    .unwrap_or_default()
            });
            return Err(DslError::new(
                format!("Circular effect binding '{name}'"),
                &chain.loc,
            ));
        }
        self.open_chains.push(chain.loc.index);
        let compiled = compile_chain(chain, self, true);
        self.open_chains.pop();
        let compiled = compiled?;
        let surface = format!("inline:{}", self.inline_count);
        self.inline_count += 1;
        let name = surface.clone();
        let loc = chain.loc.clone();
        self.pending
            .as_mut()
            .expect("chain arguments compile only while arguments resolve")
            .push(InlineChain {
                surface: name,
                chain: compiled,
            });
        Ok(Evaluated::Surface(SurfaceRef { name: surface, loc }))
    }
}

pub(super) fn compile_plan(source: &str, source_name: &str) -> Result<RenderPlan, DslError> {
    let ast = parse_dsl(source, source_name)?;
    if ast.search.is_empty() {
        return Err(DslError::new("Missing required search directive", &ast.loc));
    }

    let (catalog, legacy_1x, edition) = if let Some(pragma) = &ast.shaders {
        let ed = crate::legacy_1x::edition(&pragma.version)
            .map_err(|error| DslError::new(error, &pragma.loc))?;
        (&ed.catalog, true, Some(ed.version.clone()))
    } else {
        let catalog =
            effect_catalog().map_err(|error| DslError::new(error.to_string(), &ast.loc))?;
        (catalog, false, None)
    };
    let mut scope = CompileScope {
        color_offsets: source.match_indices('#').map(|(index, _)| index).collect(),
        control_flow: Vec::new(),
        catalog,
        seed: ast.seed,
        names: draws::Names::for_program(&ast),
        parts: parts::Parts::new(&ast.parts)?,
        expanding: BTreeSet::new(),
        open_chains: Vec::new(),
        expanding_names: Vec::new(),
        saved: Vec::new(),
        value_key: None,
        search: ast.search.clone(),
        legacy_1x,
        bindings: BTreeMap::new(),
        seen_ids: BTreeSet::new(),
        next_let_id_origin: 0,
        taken_let_ids: BTreeSet::new(),
        diagnostics: Vec::new(),
        pending: None,
        inline_count: 0,
        pending_names: None,
    };
    // Statement order (upstream 9cc041d0): a chain sees only the lets declared
    // at or before its own statement index; a later `let` of the same name
    // reassigns it for later statements; reading a pending name reports S003.
    let mut next_binding = 0usize;
    let mut chains = Vec::new();
    for (chain_index, chain) in ast.chains.iter().enumerate() {
        scope.parts.statement = chain_index;
        declare_through(chain_index, &ast.bindings, &mut next_binding, &mut scope)?;
        // pendingNames covers the whole chain compile, including inline
        // chains: every argument position reports a pending read, as upstream
        // does.
        scope.pending_names = Some(
            ast.bindings[next_binding..]
                .iter()
                .map(|binding| binding.name.clone())
                .collect(),
        );
        parts::statement(chain, &mut scope, &mut chains)?;
        scope.pending_names = None;
    }
    declare_through(usize::MAX, &ast.bindings, &mut next_binding, &mut scope)?;
    let last_written = chains
        .iter()
        .flat_map(|chain| &chain.steps)
        .fold(None, |last, step| match step {
            RenderStep::Write { surface, .. } => Some(surface.clone()),
            _ => last,
        });
    let render_surface = ast
        .render
        .as_ref()
        .map(|surface| surface.name.clone())
        .or(last_written)
        .or_else(|| (!scope.control_flow.is_empty()).then(String::new))
        .ok_or_else(|| {
            DslError::new(
                "No render surface specified and no write() found - add render(oN) or write(oN)",
                &ast.loc,
            )
        })?;
    let (element_keys, media_steps) = assign_plan_media_steps(&mut chains, catalog);
    Ok(RenderPlan {
        control_flow: scope.control_flow,
        search: ast.search.clone(),
        shaders: ast.shaders.clone(),
        edition,
        diagnostics: scope.diagnostics,
        chains,
        element_keys,
        media_steps,
        render_surface,
        ast,
    })
}

pub fn compile_dsl(source: &str, source_name: &str) -> Result<RenderPlan, DslError> {
    let plan = compile_plan(source, source_name)?;
    // Upstream stops the program when a diagnostic has error severity
    // (runtime/compiler.js: `ERR_COMPILATION_FAILED`), so a value the
    // validator could not use cannot reach the renderer.
    if let Some(error) = plan
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == "error")
    {
        return Err(DslError::new(error.message.clone(), &error.loc));
    }
    Ok(plan)
}

fn assign_plan_media_steps(
    chains: &mut [CompiledChain],
    catalog: &EffectCatalog,
) -> (BTreeMap<String, ElementKey>, Vec<MediaStep>) {
    fn visit_chain(
        chain: &mut CompiledChain,
        catalog: &EffectCatalog,
        next_step_index: &mut usize,
        element_keys: &mut BTreeMap<String, ElementKey>,
        media_steps: &mut Vec<MediaStep>,
    ) {
        for step in &mut chain.steps {
            match step {
                RenderStep::Effect {
                    effect_id,
                    inline_chains,
                    element_id,
                    step_index,
                    state_key,
                    media_texture_id,
                    ..
                } => {
                    for inline in inline_chains {
                        visit_chain(
                            &mut inline.chain,
                            catalog,
                            next_step_index,
                            element_keys,
                            media_steps,
                        );
                    }
                    let idx = *next_step_index;
                    *next_step_index += 1;
                    *step_index = Some(idx);
                    let op = effect_id.replace('/', ".");
                    let computed_state_key = element_id
                        .as_deref()
                        .filter(|id| !id.is_empty())
                        .map(|id| state_key_for_step(idx, Some(id), Some(effect_id.as_str())));
                    *state_key = computed_state_key.clone();
                    let ext_tex = catalog
                        .effects
                        .get(effect_id.as_str())
                        .and_then(|def| def.external_texture.as_deref())
                        .filter(|name| !name.is_empty());
                    let computed_media_id = ext_tex.map(|ext| {
                        if let Some(key) = &computed_state_key {
                            format!("{key}_{ext}")
                        } else {
                            format!("{ext}_step_{idx}")
                        }
                    });
                    *media_texture_id = computed_media_id.clone();
                    if let (Some(ext), Some(texture_id)) = (ext_tex, &computed_media_id) {
                        media_steps.push(MediaStep {
                            step_index: idx,
                            op: op.clone(),
                            texture_id: texture_id.clone(),
                            external_texture: ext.to_string(),
                            state_key: computed_state_key.clone(),
                            id: computed_state_key.as_ref().and_then(|_| element_id.clone()),
                        });
                    }
                    if let (Some(id), Some(key)) = (element_id.as_ref(), computed_state_key) {
                        if !id.is_empty() {
                            element_keys.insert(
                                id.clone(),
                                ElementKey {
                                    op,
                                    key,
                                    media_texture_id: computed_media_id,
                                },
                            );
                        }
                    }
                }
                RenderStep::Read { .. }
                | RenderStep::Write { .. }
                | RenderStep::Read3d { .. }
                | RenderStep::Write3d { .. } => {
                    *next_step_index += 1;
                }
            }
        }
    }

    let mut next_step_index = 0usize;
    let mut element_keys = BTreeMap::new();
    let mut media_steps = Vec::new();
    for chain in chains {
        visit_chain(
            chain,
            catalog,
            &mut next_step_index,
            &mut element_keys,
            &mut media_steps,
        );
    }
    (element_keys, media_steps)
}

// Declares every binding whose statement index has arrived. A binding's
// planIndex is the number of chain statements written before its `let`.
fn declare_through(
    chain_index: usize,
    bindings: &[DslBinding],
    next_binding: &mut usize,
    scope: &mut CompileScope,
) -> Result<(), DslError> {
    while *next_binding < bindings.len() && bindings[*next_binding].plan_index <= chain_index {
        declare_binding(&bindings[*next_binding], scope)?;
        *next_binding += 1;
    }
    Ok(())
}

fn mark_let_ids_part_item(item: &mut super::PartItem, next_origin: &mut usize) {
    match item {
        super::PartItem::Let(binding) => mark_let_ids_value(&mut binding.value, next_origin),
        super::PartItem::Chain(chain) | super::PartItem::Tail(chain) => {
            mark_let_ids_chain(chain, next_origin);
        }
    }
}

fn mark_let_ids_call(call: &mut DslCall, next_origin: &mut usize) {
    for arg in &mut call.args {
        if arg.name.as_deref() == Some("_id") && arg.let_id_origin.is_none() {
            *next_origin += 1;
            arg.let_id_origin = Some(*next_origin);
        }
        mark_let_ids_value(&mut arg.value, next_origin);
    }
}

fn mark_let_ids_chain(chain: &mut DslChain, next_origin: &mut usize) {
    for element in &mut chain.calls {
        match element {
            DslChainElement::Call(call) => mark_let_ids_call(call, next_origin),
            DslChainElement::Subchain(subchain) => {
                for call in &mut subchain.body {
                    mark_let_ids_call(call, next_origin);
                }
            }
            DslChainElement::Maybe {
                probability, body, ..
            } => {
                mark_let_ids_value(probability, next_origin);
                for item in body {
                    mark_let_ids_part_item(item, next_origin);
                }
            }
            DslChainElement::Control(control) => match control {
                super::DslControl::If(branches) => {
                    for branch in branches {
                        if let Some(cond) = &mut branch.condition {
                            mark_let_ids_value(cond, next_origin);
                        }
                        for item in &mut branch.body {
                            mark_let_ids_part_item(item, next_origin);
                        }
                    }
                }
                super::DslControl::Return(Some(value)) => mark_let_ids_value(value, next_origin),
                super::DslControl::Break
                | super::DslControl::Continue
                | super::DslControl::Return(None) => {}
            },
        }
    }
}

fn mark_let_ids_value(value: &mut DslValue, next_origin: &mut usize) {
    match value {
        DslValue::Chain(chain) => mark_let_ids_chain(chain, next_origin),
        DslValue::Call(call) => mark_let_ids_call(call, next_origin),
        DslValue::Array { values, .. } | DslValue::Vector { values, .. } => {
            for item in values {
                mark_let_ids_value(item, next_origin);
            }
        }
        DslValue::Unary { argument, .. } => mark_let_ids_value(argument, next_origin),
        DslValue::Binary { left, right, .. } => {
            mark_let_ids_value(left, next_origin);
            mark_let_ids_value(right, next_origin);
        }
        DslValue::Function(_)
        | DslValue::Number(_)
        | DslValue::String(_)
        | DslValue::Bool(_)
        | DslValue::Surface(_)
        | DslValue::Identifier { .. } => {}
    }
}

fn extract_call_id(
    call: &DslCall,
    scope: &mut CompileScope,
) -> Result<Option<(String, Location)>, DslError> {
    let Some(last_idx) = call
        .args
        .iter()
        .rposition(|arg| arg.name.as_deref() == Some("_id"))
    else {
        return Ok(None);
    };
    let id_arg = &call.args[last_idx];
    let id = match &id_arg.value {
        DslValue::String(id) if is_valid_element_id(id) => id.clone(),
        _ => {
            return Err(DslError::new(
                "S001: _id: takes a string literal of letters, digits and '_' that starts with a letter",
                &id_arg.loc,
            ));
        }
    };
    if let Some(origin) = id_arg.let_id_origin {
        if !scope.taken_let_ids.insert(origin) {
            return Err(DslError::new(
                format!(
                    "S011: _id: \"{id}\" is in a 'let' value used more than once, so its uses would share one id"
                ),
                &id_arg.loc,
            ));
        }
    }
    scope.parts.check_id(call)?;
    Ok(Some((id, id_arg.loc.clone())))
}

fn record_element_id(
    extracted: Option<(String, Location)>,
    seen_ids: &mut BTreeSet<String>,
    diagnostics: &mut Vec<DslDiagnostic>,
) -> Option<String> {
    let (id, loc) = extracted?;
    if !seen_ids.insert(id.clone()) {
        diagnostics.push(DslDiagnostic {
            code: "S010".into(),
            severity: "warning".into(),
            message: format!(
                "Duplicate _id: \"{id}\": another element, compiled before this one, keeps it"
            ),
            loc,
        });
        None
    } else {
        Some(id)
    }
}

// Declares one let. Statement order (upstream 9cc041d0): a later `let` of the
// same name reassigns it for later statements, so a duplicate name is not an
// error. A bare identifier value must name something resolvable now (an
// earlier binding, an alias, or an effect), as upstream's declareVar requires.
// Upstream's validator rejects a let whose value is the bare `null` or
// `undefined` literal (S004). The tokenizer keeps both words as identifiers, so
// the check runs wherever a let is declared: top level, inside a part, and in a
// `maybe` or control body. A read of either word outside a let still reports
// S003, as it did before.
fn reject_null_undefined(binding: &DslBinding) -> Result<(), DslError> {
    if let DslValue::Identifier { name, loc } = &binding.value {
        if matches!(name.as_str(), "null" | "undefined") {
            return Err(DslError::new("Cannot assign null or undefined", loc));
        }
    }
    Ok(())
}

fn declare_binding(binding: &DslBinding, scope: &mut CompileScope) -> Result<(), DslError> {
    reject_null_undefined(binding)?;
    let mut marked = binding.clone();
    mark_let_ids_value(&mut marked.value, &mut scope.next_let_id_origin);
    let binding = &marked;
    if let DslValue::Identifier { name, loc } = &binding.value {
        if name == &binding.name && scope.bindings.contains_key(name) {
            return Err(DslError::new(
                format!("S001: Automation cycle detected: {name} -> {name}"),
                loc,
            ));
        }
        // A copy that walks back to this name re-enters its first declaration,
        // so `let a = noise` then `let noise = a` is a cycle at the second
        // `let`, whether or not a later call reads it. A copy to any other
        // name stays an alias, and a bare effect name that names no binding is
        // still a valid first value.
        if name != &binding.name {
            let mut path = vec![binding.name.clone(), name.clone()];
            let mut current = name.as_str();
            for _ in 0..scope.bindings.len() {
                let Some(Binding::Alias(next)) = scope.bindings.get(current) else {
                    break;
                };
                path.push(next.clone());
                if next == &binding.name {
                    return Err(DslError::new(
                        format!("S001: Automation cycle detected: {}", path.join(" -> ")),
                        loc,
                    ));
                }
                current = next.as_str();
            }
        }
    }
    let check_held = |call: &DslCall| {
        if draws::last_args(call).any(|arg| draws::contains_random(&arg.value)) {
            return Err(DslError::new(
                format!(
                    "S013: Random calls in an effect held by a let are not supported yet: '{}'",
                    binding.name
                ),
                &binding.loc,
            ));
        }
        Ok(())
    };
    if let DslValue::Chain(chain) = &binding.value {
        for element in &chain.calls {
            // The validator checks effect calls. Part uses and value nodes
            // can draw their own arguments, even when held in a chain.
            if let DslChainElement::Call(call) = element {
                if !matches!(call.name.as_str(), "use" | "osc" | "midi" | "audio") {
                    check_held(call)?;
                }
            }
        }
        let stored = held::chain(chain, scope, Some(&binding.name))?;
        scope.bindings.insert(binding.name.clone(), stored);
        return Ok(());
    }
    if let DslValue::Call(call) = &binding.value {
        if !matches!(call.name.as_str(), "osc" | "midi" | "audio") && !draws::is_random(&call.name)
        {
            check_held(call)?;
            let value = held::partial(&binding.name, call, scope)?;
            scope.bindings.insert(binding.name.clone(), value);
            return Ok(());
        }
    }
    if let Some(alias) = alias_binding(&binding.value, scope) {
        let alias = held::copy(binding, &alias, scope)?;
        scope.bindings.insert(binding.name.clone(), alias);
        return Ok(());
    }
    if let DslValue::Identifier { name, loc } = &binding.value {
        let name = name.as_str();
        if !name.contains('.')
            && !scope.bindings.contains_key(name)
            && !super::state::state_name(name)
            && !resolvable_effect(scope, name)
        {
            let loc = loc.clone();
            return Err(DslError::new(
                format!("S003: Variable used before assignment: '{name}'"),
                &loc,
            ));
        }
    }
    let key = scope.names.let_key(&binding.name, false);
    // Draw value lets while their defining scope is active, even if a later
    // declaration shadows the value before a call uses it.
    let value = if draws::contains_random(&binding.value) {
        let previous = scope.value_key.replace(key.clone());
        let result = match &binding.value {
            DslValue::Call(call) if call.name == "pick" => {
                match random::select(call, scope, 0, &[])? {
                    random::Selection::Chain(expr) => {
                        let chosen = held::chosen(expr, scope)?;
                        scope.value_key = previous;
                        scope.bindings.insert(binding.name.clone(), chosen);
                        return Ok(());
                    }
                    random::Selection::Scalar(Evaluated::Identifier(name)) => {
                        if !name.contains('.')
                            && !scope.bindings.contains_key(&name)
                            && !valid_pick_reference(&name)
                            && !resolvable_effect(scope, &name)
                        {
                            return Err(DslError::new(
                                format!("S003: Variable used before assignment: '{name}'"),
                                &binding.loc,
                            ));
                        }
                        Ok(Evaluated::Identifier(name))
                    }
                    random::Selection::Scalar(value) => Ok(value),
                }
            }
            _ => evaluate_value(&binding.value, scope, 0, &[]),
        };
        scope.value_key = previous;
        Some(result?)
    } else if let DslValue::Identifier { name, .. } = &binding.value {
        match scope.bindings.get(name) {
            Some(Binding::Value {
                resolved: true,
                value,
                ..
            }) => value.clone(),
            _ => None,
        }
    } else {
        None
    };
    scope.bindings.insert(
        binding.name.clone(),
        Binding::Value {
            expr: binding.value.clone(),
            key,
            seed: scope.seed,
            resolved: value.is_some(),
            value,
        },
    );
    Ok(())
}

// The parser keeps these surface references and state values as identifiers.
fn valid_pick_reference(name: &str) -> bool {
    let prefix = name.trim_end_matches(|ch: char| ch.is_ascii_digit());
    super::state::state_name(name)
        || matches!(
            name,
            "mouse" | "resolution" | "a" | "u1" | "u2" | "u3" | "u4" | "b1" | "b2" | "a1" | "a2"
        )
        || (prefix != name
            && matches!(
                prefix,
                "s" | "vol" | "geo" | "mesh" | "xyz" | "vel" | "rgba"
            ))
}

// An effect alias declares when the name resolves in the search namespaces, as
// upstream's registry lookup does.
fn resolvable_effect(scope: &CompileScope, name: &str) -> bool {
    scope.search.iter().any(|namespace| {
        scope
            .catalog
            .effects
            .contains_key(&format!("{namespace}/{name}"))
    })
}

// Upstream `let x = noise` makes `x` an alias of the effect function, and
// `let y = x` copies a partial or an alias (the validator stores the symbol's
// expression and substitutes it where `y` is used).
fn alias_binding(value: &DslValue, scope: &CompileScope) -> Option<Binding> {
    let DslValue::Identifier { name, .. } = value else {
        return None;
    };
    if name.contains('.') {
        return None;
    }
    match scope.bindings.get(name) {
        Some(Binding::Partial(partial)) => Some(Binding::Partial(partial.clone())),
        Some(Binding::Chain(chain)) => Some(Binding::Chain(chain.clone())),
        Some(Binding::Alias(alias)) => Some(Binding::Alias(alias.clone())),
        Some(Binding::Value { .. }) => None,
        None => scope
            .search
            .iter()
            .any(|namespace| {
                scope
                    .catalog
                    .effects
                    .contains_key(&format!("{namespace}/{name}"))
            })
            .then(|| Binding::Alias(name.clone())),
    }
}

fn call_definition(call: &DslCall, scope: &CompileScope) -> Option<&'static EffectDefinition> {
    let namespaces = call
        .namespace
        .as_ref()
        .map_or(scope.search.as_slice(), std::slice::from_ref);
    namespaces
        .iter()
        .find_map(|ns| scope.catalog.effects.get(&format!("{ns}/{}", call.name)))
}

fn element_id(call: &DslCall) -> Option<&str> {
    call.args
        .iter()
        .rev()
        .find_map(|arg| match (&arg.name, &arg.value) {
            (Some(name), DslValue::String(value)) if name == "_id" => Some(value.as_str()),
            _ => None,
        })
}

fn local_seed(value: &DslValue) -> Option<f64> {
    match value {
        DslValue::Number(n) => Some(*n),
        DslValue::Unary {
            operator, argument, ..
        } => {
            let n = local_seed(argument)?;
            Some(if operator == "-" { -n } else { n })
        }
        DslValue::Binary {
            left,
            right,
            operator,
            ..
        } => {
            let a = local_seed(left)?;
            let b = local_seed(right)?;
            match operator.as_str() {
                "+" => Some(a + b),
                "-" => Some(a - b),
                "*" => Some(a * b),
                "/" => Some(a / b),
                "%" => {
                    if b == 0.0 {
                        None
                    } else {
                        Some(a % b)
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn draw_key(
    call: &DslCall,
    call_id: Option<&str>,
    op: String,
    scope: &mut CompileScope,
    held: Option<String>,
    inline: bool,
    pinned: bool,
) -> String {
    if let Some(key) = held {
        return if pinned { op } else { key };
    }
    if inline && scope.counted(call) {
        if pinned {
            return op;
        }
        if let Some(prefix) = &scope.value_key {
            return format!("{prefix}/e:{op}");
        }
    }
    let occurrence = scope.names.occurrence(op.rsplit('.').next().unwrap_or(&op));
    let (label, collision) = scope.names.assign(&occurrence, call_id);
    if collision {
        scope.diagnostics.push(DslDiagnostic {
            severity: "warning".into(),
            code: "S014".into(),
            message: format!(
                "'{occurrence}' is another element's _id:, so this element draws as '{label}'"
            ),
            loc: call.loc.clone(),
        });
    }
    if pinned {
        return op;
    }
    if inline {
        if let Some(prefix) = &scope.value_key {
            return format!("{prefix}/e:{op}");
        }
    }
    scope.names.scoped(&format!("{op}@{label}"))
}

fn inherit_seeds(
    def: &EffectDefinition,
    args: &mut NormalizedArguments,
    seed: Option<u32>,
    key: Option<&str>,
    origin: Option<&str>,
) -> Vec<String> {
    let mut inherited = Vec::new();
    let (Some(seed), Some(key)) = (seed, key) else {
        return inherited;
    };
    for name in &def.param_names {
        let spec = &def.params[name];
        let metadata = &spec.metadata;
        if !metadata
            .get("inheritsSeed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(name == "seed")
            || args.explicit_params.contains(name)
        {
            continue;
        }
        let (Some(min), Some(max)) = (
            metadata.get("min").and_then(JsonValue::as_f64),
            metadata.get("max").and_then(JsonValue::as_f64),
        ) else {
            continue;
        };
        let param = draws::parameter(def, name, origin);
        let draw = draws::draw(seed, &format!("{key}/{param}/inherit"));
        let n = draws::integer(draw, min.ceil() as i32, max.floor() as i32);
        let value = if spec.parameter_type == "int" {
            ParamValue::Int(n)
        } else {
            ParamValue::Float(n as f32)
        };
        args.params.insert(name.clone(), value);
        inherited.push(name.clone());
    }
    inherited
}

// Compiles one chain. A statement chain that begins with a generator must end
// with write(oN). A chain argument (`inline`) needs no write(): its last image
// is the argument's surface.
fn compile_chain(
    chain: &DslChain,
    scope: &mut CompileScope,
    inline: bool,
) -> Result<CompiledChain, DslError> {
    let catalog = scope.catalog;
    let mut steps = Vec::new();
    let mut has_image = false;
    let mut has_volume = false;
    let mut starts_with_generator = false;
    let mut open_loop: Option<Location> = None;
    let mut split_origins = BTreeMap::new();
    let mut calls = parts::Calls::new(chain);
    let mut maybe_states = Vec::new();
    while let Some(event) = calls.next(scope)? {
        let mut call = match event {
            parts::Event::Call(call) => call,
            parts::Event::BeginMaybe(taken) => {
                maybe_states.push((!taken).then(|| {
                    (
                        steps.len(),
                        has_image,
                        has_volume,
                        starts_with_generator,
                        open_loop.clone(),
                        scope.seen_ids.clone(),
                        scope.diagnostics.len(),
                    )
                }));
                continue;
            }
            parts::Event::EndMaybe => {
                if let Some((length, image, volume, generator, loop_start, ids, diagnostics)) =
                    maybe_states.pop().expect("balanced maybe")
                {
                    steps.truncate(length);
                    has_image = image;
                    has_volume = volume;
                    starts_with_generator = generator;
                    open_loop = loop_start;
                    scope.seen_ids = ids;
                    // Skipped calls are validated but do not claim element IDs.
                    let skipped = scope.diagnostics.split_off(diagnostics);
                    scope
                        .diagnostics
                        .extend(skipped.into_iter().filter(|d| d.code != "S010"));
                }
                continue;
            }
        };
        let index = steps.len();
        let bound = if inline {
            scope.call_binding(&call)
        } else {
            scope.bound(&call.name, &call.loc).cloned()
        };
        let mut held_key = scope.saved_key(&call);
        let saved_depth = scope.saved.len();
        let mut value_binding_call = false;
        match bound {
            Some(Binding::Alias(alias)) => call.name = alias,
            Some(Binding::Chain(chosen)) => {
                // A saved chain is not an effect: `a()` where `a` holds a
                // multi-call chain is an unknown effect. `S001: Unknown
                // effect` is this engine's text; the pinned CPU validator
                // a9f7c28 refuses the same source with `Binding "a" is not
                // callable` and no code. Only a single stored call can stand
                // in for one effect call.
                match chosen.chain.calls.as_slice() {
                    [DslChainElement::Call(stored)] => {
                        // A saved chain of one call can still hold itself as an
                        // argument (`let c = (blendMode(blendTex: noise().c()))`),
                        // which re-enters this same expansion. The open-argument
                        // guard in `compile_inline_chain` catches that reentry.
                        scope.expanding_names.push(call.name.clone());
                        scope.saved.push(chosen.saved);
                        call = merge_partial(stored, &call)?;
                        if let Some(def) = call_definition(&call, scope) {
                            let op = draws::operation(def, draws::origin(&call, def)?);
                            held_key = Some(scope.names.scoped(&format!("{op}@{}", call.name)));
                        }
                    }
                    // A `let` may reuse a built-in effect's name for the chain
                    // it stores (`let solid = noise().noise()`). The pinned
                    // validator still resolves a direct call of that name to
                    // the built-in effect, so the saved chain shadows the name
                    // only where a chain is used as a value. The direct call
                    // below resolves through the catalog; only a name that is
                    // no effect at all stays unknown.
                    _ if call_definition(&call, scope).is_none() => {
                        return Err(DslError::new(
                            format!("S001: Unknown effect: '{}'", call.name),
                            &call.loc,
                        ));
                    }
                    _ => {}
                }
            }
            Some(Binding::Partial(partial)) => {
                // A bare argument expands through a synthetic call to its binding.
                if partial.call.name == "read" && !scope.expanding.contains(&call.name) {
                    return Err(DslError::new(
                        format!("S001: Unknown effect: '{}'", call.name),
                        &call.loc,
                    ));
                }
                // The stored callee named no effect, so the partial holds no
                // key. A rebind of that name can make it one; follow the
                // declaration then, so a bare use draws under the same element
                // a copy (`let t = c`) draws under. Without the rebind the
                // callee stays unknown and the error below is unchanged.
                let partial = match held::follow_declared(&partial, scope)? {
                    Some(followed) => followed,
                    None => partial,
                };
                held_key = partial.key.map(|key| {
                    if scope.counted(&call) {
                        format!("{}@{}", key.prefix, key.own_name)
                    } else {
                        key.at_call(&call, scope)
                    }
                });
                // A saved effect that refers to itself re-enters its own
                // expansion: `let c = blendMode(blendTex: noise().c())`. The
                // open-argument guard in `compile_inline_chain` catches the
                // reentry at the repeated argument, including through a copy or
                // a shadowing let of the same declaration.
                scope.expanding_names.push(call.name.clone());
                scope.saved.push(partial.saved);
                call = merge_partial(&partial.call, &call)?;
            }
            Some(Binding::Value { .. }) => {
                value_binding_call = true;
            }
            None => {}
        }
        let extracted_id = extract_call_id(&call, scope)?;
        call.args.retain(|a| a.name.as_deref() != Some("_id"));
        let definition = call_definition(&call, scope);
        // `_skip` is a chain-element directive (upstream `skipIf`), never a
        // parameter: a true value keeps the prior live input/domain and adds no
        // transition, so no call form may forward it to normalize_arguments.
        // That holds for inline starters as much as for read().
        let skip_element = call
            .args
            .iter()
            .rev()
            .find(|a| a.name.as_deref() == Some("_skip"))
            .is_some_and(|a| matches!(a.value, DslValue::Bool(true)));
        call.args.retain(|a| a.name.as_deref() != Some("_skip"));
        if definition.is_some() {
            call.args = draws::last_args(&call).cloned().collect();
        }
        let pinned = call
            .args
            .iter()
            .rev()
            .find(|arg| arg.name.as_deref() == Some("_seed"))
            .map(|arg| {
                if draws::contains_random(&arg.value) {
                    return Err(DslError::new(
                        "S013: A random call cannot set _seed: it must be a literal",
                        &call.loc,
                    ));
                }
                local_seed(&arg.value)
                    .filter(|n| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(n))
                    .map(|n| n as u32)
                    .ok_or_else(|| {
                        DslError::new(
                            "S012: _seed must be a whole number from 0 to 4294967295",
                            &arg.loc,
                        )
                    })
            })
            .transpose()?;
        call.args.retain(|arg| arg.name.as_deref() != Some("_seed"));
        let enclosing_seed = scope.seed;
        let origin = match definition {
            Some(def) if !scope.legacy_1x => draws::origin(&call, def)?,
            _ => None,
        };
        let split = if let (Some(name), Some(def)) = (origin, definition) {
            call.args
                .retain(|arg| arg.name.as_deref() != Some("_drawOp"));
            def.draw_keys[name].split
        } else {
            false
        };
        let parent = origin
            .filter(|_| split)
            .and_then(|name| split_origins.get(name))
            .cloned();
        let inherited_parent = parent.is_some();
        let (key, seed) = parent.unwrap_or_else(|| {
            let key = definition.map(|def| {
                draw_key(
                    &call,
                    extracted_id.as_ref().map(|(id, _)| id.as_str()),
                    draws::operation(def, origin),
                    scope,
                    held_key,
                    inline,
                    pinned.is_some(),
                )
            });
            (key, pinned.or(enclosing_seed))
        });
        if let Some(name) = origin.filter(|_| !split) {
            split_origins.insert(name, (key.clone(), seed));
        }
        scope.seed = seed;
        // Chain arguments compile while the arguments resolve; they belong to
        // this call.
        let outer_pending = scope.pending.take();
        scope.pending = Some(Vec::new());
        // A literal write destination takes precedence over a same-named binding.
        if !scope.legacy_1x && call.name == "write" {
            if let [arg] = call.args.as_mut_slice() {
                if arg.name.is_none()
                    && matches!(&arg.value, DslValue::Identifier { name, .. } if name == "none")
                {
                    arg.value = DslValue::Surface(SurfaceRef {
                        name: "none".into(),
                        loc: arg.loc.clone(),
                    });
                }
            }
        }
        let resolved = resolve_args(&call.args, scope, definition, key.as_deref(), origin);
        scope.saved.truncate(saved_depth);
        scope.expanding_names.truncate(saved_depth);
        scope.seed = enclosing_seed;
        let inline_chains = scope.pending.take().unwrap_or_default();
        scope.pending = outer_pending;
        let args = resolved?;
        let call_loc = call.loc.clone();

        if call.name == "read" {
            // Position is checked before the argument: a mid-chain read is a
            // placement error even when its target is not a surface.
            if index != 0 {
                return Err(DslError::new("read(surface) must begin a chain", &call_loc));
            }
            let surface = one_surface_argument(
                &args,
                &call_loc,
                "read(surface) requires a surface reference o0 through o7",
            )?;
            record_element_id(extracted_id, &mut scope.seen_ids, &mut scope.diagnostics);
            steps.push(RenderStep::Read {
                surface,
                loc: call_loc,
            });
            has_image = true;
            continue;
        }
        if call.name == "write" {
            if open_loop.is_some() {
                return Err(DslError::new(
                    "loopBegin must be closed by loopEnd before write",
                    &call_loc,
                ));
            }
            let surface = one_surface_argument(
                &args,
                &call_loc,
                "write(surface) requires a surface reference o0 through o7",
            )?;
            if !has_image {
                return Err(DslError::new(
                    "write(surface) requires a current image",
                    &call_loc,
                ));
            }
            record_element_id(extracted_id, &mut scope.seen_ids, &mut scope.diagnostics);
            steps.push(RenderStep::Write {
                surface,
                loc: call_loc,
            });
            continue;
        }
        // Built-in volume I/O (upstream `_write3d` and `_read3d`). write3d
        // stores the current volume and geometry under the two names and passes
        // the chain through; read3d starts a chain from them. A mid-chain
        // read3d() is not a starter, so it fails below as an unknown effect, as
        // a one-argument read3d() at a chain start does.
        if call.name == "write3d" {
            // Upstream's lexer reserves write3d, so it cannot start a chain.
            if index == 0 {
                return Err(DslError::new(
                    "Expected effect or IO function name",
                    &call_loc,
                ));
            }
            if open_loop.is_some() {
                return Err(DslError::new(
                    "loopBegin must be closed by loopEnd before write",
                    &call_loc,
                ));
            }
            let Some((volume, geometry)) = volume_references(&call) else {
                return Err(DslError::new("Expected surface reference", &call_loc));
            };
            record_element_id(extracted_id, &mut scope.seen_ids, &mut scope.diagnostics);
            steps.push(RenderStep::Write3d {
                volume,
                geometry,
                loc: call_loc,
            });
            continue;
        }
        if index == 0 && call.name == "read3d" {
            if let Some((volume, geometry)) = read3d_references(&call) {
                record_element_id(extracted_id, &mut scope.seen_ids, &mut scope.diagnostics);
                steps.push(RenderStep::Read3d {
                    volume,
                    geometry,
                    loc: call_loc,
                });
                has_volume = true;
                continue;
            }
        }

        let namespaces: Vec<String> = call
            .namespace
            .clone()
            .map(|namespace| vec![namespace])
            .unwrap_or_else(|| scope.search.clone());
        let effect_id = namespaces
            .iter()
            .map(|namespace| format!("{namespace}/{}", call.name))
            .find(|effect_id| catalog.effects.contains_key(effect_id.as_str()))
            .ok_or_else(|| {
                if value_binding_call {
                    DslError::new(
                        format!("Binding {:?} is not callable", call.name),
                        &call_loc,
                    )
                } else {
                    DslError::new(
                        format!(
                            "Unknown effect {:?} in search namespaces {}",
                            call.name,
                            namespaces.join(", ")
                        ),
                        &call_loc,
                    )
                }
            })?;
        let definition = &catalog.effects[&effect_id];
        let mut requires_bound_surface_to_start = false;
        let mut inline_starter = false;
        let received_image = has_image;
        let received_volume = has_volume;
        match definition.domain.as_str() {
            "volume-generator" => {
                if index != 0 && !(definition.iterated && has_volume) {
                    if scope.legacy_1x || definition.starter == Some(false) {
                        return Err(DslError::new(
                            format!("Generator {effect_id} must begin a chain"),
                            &call_loc,
                        ));
                    }
                    inline_starter = true;
                }
                if index == 0 {
                    starts_with_generator = true;
                }
                has_volume = true;
            }
            "volume-filter" => {
                if !has_volume {
                    return Err(DslError::new(
                        format!("volume filter {effect_id} requires a volume input"),
                        &call_loc,
                    ));
                }
            }
            "volume-renderer" => {
                if !has_volume {
                    return Err(DslError::new(
                        format!("volume renderer {effect_id} requires a volume input"),
                        &call_loc,
                    ));
                }
                has_image = true;
            }
            "loop-begin" => {
                if !has_image {
                    return Err(DslError::new(
                        format!("{effect_id} requires a current image"),
                        &call_loc,
                    ));
                }
                if open_loop.is_some() {
                    return Err(DslError::new(
                        "nested loopBegin regions are not supported",
                        &call_loc,
                    ));
                }
                open_loop = Some(call_loc.clone());
            }
            "loop-end" => {
                if open_loop.is_none() {
                    return Err(DslError::new(
                        "loopEnd has no matching loopBegin",
                        &call_loc,
                    ));
                }
                if !has_image {
                    return Err(DslError::new(
                        format!("{effect_id} requires a current image"),
                        &call_loc,
                    ));
                }
                open_loop = None;
            }
            _ if is_starter_effect(definition) => {
                if index != 0 {
                    if scope.legacy_1x {
                        return Err(DslError::new(
                            format!("Generator {effect_id} must begin a chain"),
                            &call_loc,
                        ));
                    }
                    inline_starter = true;
                } else {
                    starts_with_generator = true;
                }
                has_image = true;
            }
            _ if !has_image => {
                let requires_input = definition
                    .passes
                    .iter()
                    .any(|pass| pass.inputs.values().any(|input| input == "inputTex"));
                if requires_input {
                    return Err(DslError::new(
                        format!(
                            "{} {effect_id} requires an input; begin with a generator or read(oN)",
                            definition.kind
                        ),
                        &call_loc,
                    ));
                }
                requires_bound_surface_to_start = true;
                has_image = true;
            }
            _ => {}
        }
        let mut normalized = normalize_arguments(
            &effect_id,
            &call.name,
            definition,
            &args,
            &scope.bindings,
            &mut scope.diagnostics,
            scope.legacy_1x,
            &call_loc,
        )?;
        let inherited_seeds = if inherited_parent {
            Vec::new()
        } else {
            inherit_seeds(definition, &mut normalized, seed, key.as_deref(), origin)
        };
        if inline_starter {
            if received_image {
                if let Some(target_input) = definition.param_names.iter().find(|pname| {
                    !normalized.explicit_params.contains(*pname)
                        && definition
                            .params
                            .get(*pname)
                            .is_some_and(|spec| spec.parameter_type == "surface")
                }) {
                    normalized
                        .surface_params
                        .insert(target_input.clone(), SurfaceBinding::Current);
                }
            } else if received_volume {
                if let Some(target_input) = definition.param_names.iter().find(|pname| {
                    !normalized.explicit_params.contains(*pname)
                        && definition.params.get(*pname).is_some_and(|spec| {
                            matches!(spec.parameter_type.as_str(), "volume" | "geometry")
                        })
                }) {
                    normalized
                        .surface_params
                        .insert(target_input.clone(), SurfaceBinding::Current);
                }
            }
        }
        // External-input effects (render/meshLoader) begin a chain with no
        // surface binding at all: their pass inputs are host-fed data
        // textures, so only effects that declare surface parameters must
        // have one bound to start.
        if requires_bound_surface_to_start
            && normalized.surface_params.is_empty()
            && definition
                .params
                .values()
                .any(|spec| spec.parameter_type == "surface")
        {
            return Err(DslError::new(
                format!(
                    "{} {effect_id} requires at least one surface input to begin a chain",
                    definition.kind
                ),
                &call_loc,
            ));
        }
        // A skipped inline starter is validated above but contributes no step:
        // the chain keeps the live input/domain it already had, so no
        // transition runs. `_skip: false` is an ordinary replacement.
        if skip_element && inline_starter {
            has_image = received_image;
            has_volume = received_volume;
            continue;
        }
        let element_id =
            record_element_id(extracted_id, &mut scope.seen_ids, &mut scope.diagnostics).map(
                |id| match scope.parts.id_scope() {
                    Some(prefix) => format!("{prefix}/{id}"),
                    None => id,
                },
            );
        steps.push(RenderStep::Effect {
            effect_id,
            params: normalized.params,
            surface_params: normalized.surface_params,
            explicit_params: normalized.explicit_params,
            inherited_seeds,
            inline_chains,
            element_id,
            step_index: None,
            state_key: None,
            media_texture_id: None,
            inline_starter,
            loc: call_loc,
        });
    }
    if let Some(location) = open_loop {
        return Err(DslError::new(
            "loopBegin must be closed by loopEnd before the chain ends",
            &location,
        ));
    }
    if !inline
        && !matches!(
            steps.last(),
            Some(RenderStep::Write { .. }) | Some(RenderStep::Write3d { .. })
        )
    {
        if matches!(steps.first(), Some(RenderStep::Read { .. })) {
            return Err(DslError::new(
                "S001: Chain must have explicit write() or write3d() target: '[Read]'",
                &chain.loc,
            ));
        }
        if starts_with_generator {
            return Err(DslError::new(
                "S006: Generator chain must end with write(oN)",
                &chain.loc,
            ));
        }
    }
    Ok(CompiledChain {
        steps,
        loc: chain.loc.clone(),
    })
}

fn is_starter_effect(definition: &EffectDefinition) -> bool {
    definition.kind == "generator"
        || definition.starter == Some(true)
        || !definition.passes.iter().any(|pass| {
            pass.inputs.values().any(|input| {
                matches!(
                    input.as_str(),
                    "inputTex"
                        | "inputTex3d"
                        | "o0"
                        | "o1"
                        | "o2"
                        | "o3"
                        | "o4"
                        | "o5"
                        | "o6"
                        | "o7"
                )
            })
        })
}

// A bare read is a surface value. A chain containing a read is not an
// effect-only argument, even when it was supplied through a let.
fn check_argument_chain(
    value: &DslValue,
    scope: &CompileScope,
    effect: &str,
    parameter: &str,
) -> Result<(), DslError> {
    let chain = match value {
        DslValue::Chain(chain) => chain,
        DslValue::Identifier { name, loc } => match scope.bound(name, loc) {
            Some(Binding::Chain(stored)) => &stored.chain,
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    if chain.calls.len() > 1
        && chain.calls.iter().any(|element| {
            matches!(element, DslChainElement::Subchain(_))
                || matches!(element, DslChainElement::Call(call) if matches!(call.name.as_str(), "read" | "read3d"))
        })
    {
        return Err(DslError::new(
            format!("S001: Chain for argument '{parameter}' in {effect}() may contain only effect calls"),
            &chain.loc,
        ));
    }
    Ok(())
}

// Keep the source node through let aliases. Evaluation alone loses the
// distinction between a color and a bracket literal with the same channels.
fn argument_node<'a>(mut node: &'a DslValue, scope: &'a CompileScope) -> &'a DslValue {
    let mut seen = BTreeSet::new();
    while let DslValue::Identifier { name, loc } = node {
        if !seen.insert(loc.index) {
            break;
        }
        let Some(Binding::Value { expr, .. }) = scope.bound(name, loc) else {
            break;
        };
        node = expr;
    }
    node
}

fn resolve_args(
    arguments: &[DslArgument],
    scope: &mut CompileScope,
    definition: Option<&EffectDefinition>,
    key: Option<&str>,
    origin: Option<&str>,
) -> Result<Vec<ResolvedArgument>, DslError> {
    let mut positional = 0;
    arguments
        .iter()
        .map(|argument| {
            let from_enum_identifier = matches!(
                &argument.value,
                DslValue::Identifier { name, .. } if !scope.bindings.contains_key(name)
            );
            let mut target = None;
            let mut restore_default = None;
            let mut skip_value = false;
            let mut surface_fallback = None;
            let mut value_key = None;
            if let (Some(def), Some(key)) = (definition, key) {
                let name = argument.name.as_ref().or_else(|| {
                    let name = def.param_names.get(positional);
                    positional += 1;
                    name
                });
                if let Some(name) = name {
                    let canonical = def
                        .param_aliases
                        .as_ref()
                        .and_then(|aliases| aliases.get(name))
                        .unwrap_or(name);
                    target = def.params.get(canonical);
                    if let Some(spec) = target.filter(|_| !scope.legacy_1x) {
                        check_argument_chain(&argument.value, scope, &def.func, canonical)?;
                        let node = argument_node(&argument.value, scope);
                        // Neither an oscillator nor a bare part use supplies an image.
                        // Pass the declared default through normalization so aliases still warn.
                        if spec.parameter_type == "surface"
                            && (spec.default.is_null()
                                || matches!(spec.default.as_str(), Some("none" | "inputTex")))
                        {
                            let is_part_use = |call: &DslCall| {
                                call.name == "use" && parts::use_target(call).is_some()
                            };
                            let no_image = match node {
                                DslValue::Call(call) => is_oscillator_value(call),
                                DslValue::Chain(chain) => matches!(chain.calls.as_slice(),
                                    [DslChainElement::Call(call)] if is_part_use(call)),
                                DslValue::Identifier { name, loc } => {
                                    matches!(scope.bound(name, loc),
                                    Some(Binding::Partial(partial)) if is_part_use(&partial.call))
                                }
                                _ => false,
                            };
                            if no_image {
                                surface_fallback = Some(spec.default.as_str().unwrap_or("none"));
                            }
                        }
                        let numeric = matches!(spec.parameter_type.as_str(), "float" | "int");
                        let malformed = matches!(
                            node, DslValue::Vector { width, values, .. } if values.len() != *width
                        );
                        let chain = canonical == "mapSource" && matches!(node, DslValue::Chain(_));
                        let components = match node {
                            DslValue::Vector { .. } => true,
                            DslValue::Array { loc, .. } => scope.color_offsets.contains(&loc.index),
                            DslValue::Call(call) => call.name == "randColor",
                            _ => false,
                        };
                        if (spec.parameter_type == "color" && malformed)
                            || (numeric && (chain || components))
                        {
                            restore_default = Some((&def.func, canonical));
                            // A rejected chain must not add a hidden render pass.
                            // A wrong-width constructor would otherwise abort evaluation.
                            skip_value = chain || malformed;
                        }
                    }
                    value_key = Some(format!("{key}/{}", draws::parameter(def, name, origin)));
                }
            }
            let mut value = if let Some(fallback) = surface_fallback {
                Evaluated::Identifier(fallback.into())
            } else if skip_value {
                Evaluated::Undefined
            } else {
                let previous = std::mem::replace(&mut scope.value_key, value_key);
                let value = evaluate_value(&argument.value, scope, 0, &[]);
                scope.value_key = previous;
                value?
            };
            if let Some((call, name)) = restore_default {
                scope.diagnostics.push(out_of_range_argument(
                    &ArgumentSite {
                        call,
                        legacy_1x: scope.legacy_1x,
                        loc: &argument.loc,
                    },
                    name,
                ));
                value = Evaluated::Undefined;
            }
            // Array elements keep their identifiers for the per-element
            // S002 diagnostic, including when the entire array was bound.
            if !scope.legacy_1x
                && target
                    .is_some_and(|spec| matches!(spec.parameter_type.as_str(), "color" | "float"))
            {
                if let (Evaluated::Array(items), DslValue::Array { values, .. }) =
                    (&mut value, argument_node(&argument.value, scope))
                {
                    for (item, node) in items.iter_mut().zip(values) {
                        if let DslValue::Identifier { name, .. } = node {
                            *item = Evaluated::Identifier(name.clone());
                        }
                    }
                }
            }
            if let Some(spec) = target.filter(|spec| {
                matches!(
                    spec.parameter_type.as_str(),
                    "float" | "int" | "member" | "enum" | "palette" | "bool" | "boolean"
                )
            }) {
                let expression = match &value {
                    Evaluated::Function(expr) => Some((**expr).clone()),
                    Evaluated::Identifier(name)
                        if super::state::state_name(name)
                            && (name != "seed" || spec.parameter_type == "int")
                            && !spec
                                .metadata
                                .get("choices")
                                .and_then(|choices| choices.get(name))
                                .is_some_and(|v| !v.is_null()) =>
                    {
                        Some(super::ScalarExpression::State(name.clone()))
                    }
                    _ => None,
                };
                if let Some(expression) = expression {
                    value = Evaluated::State(super::StateParameter {
                        expression,
                        call_seed: scope.seed.unwrap_or(0),
                    });
                }
            }
            Ok(ResolvedArgument {
                name: argument.name.clone(),
                value,
                from_enum_identifier,
                loc: argument.loc.clone(),
            })
        })
        .collect()
}

// `resolving` threads the chain of binding names currently being resolved so a
// cyclic let set (`let a = b`, `let b = a`) fails instead of looping forever,
// as upstream's validator substitution detects the same cycle. `osc_depth` is
// the automation nesting depth: only oscillator fields deepen it.
fn evaluate_value(
    value: &DslValue,
    scope: &mut CompileScope,
    osc_depth: usize,
    resolving: &[String],
) -> Result<Evaluated, DslError> {
    match value {
        DslValue::Number(value) => Ok(Evaluated::Number(*value)),
        DslValue::Function(expr) => Ok(Evaluated::Function(expr.clone())),
        DslValue::String(value) => Ok(Evaluated::String(value.clone())),
        DslValue::Bool(value) => Ok(Evaluated::Bool(*value)),
        DslValue::Surface(surface) => Ok(Evaluated::Surface(surface.clone())),
        DslValue::Array { values, .. } => values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                random::child(value, scope, osc_depth, resolving, &format!("c{index}"))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Evaluated::Array),
        DslValue::Identifier { name, loc } => match scope.bound(name, loc) {
            Some(Binding::Value {
                resolved,
                value: bound,
                ..
            }) if *resolved => Ok(bound.clone().expect("resolved bindings hold a value")),
            Some(Binding::Chain(stored)) => {
                let stored = stored.clone();
                if scope.pending.is_none() || !scope.expanding.insert(name.clone()) {
                    return Err(DslError::new(
                        format!("Cannot expand effect chain '{name}' here"),
                        loc,
                    ));
                }
                scope.saved.push(stored.saved);
                let result = scope.compile_inline_chain(&stored.chain);
                scope.saved.pop();
                scope.expanding.remove(name);
                result
            }
            Some(Binding::Partial(partial)) if scope.pending.is_some() => {
                if partial.call.name == "read" {
                    if let Some(id_arg) = partial
                        .call
                        .args
                        .iter()
                        .rev()
                        .find(|arg| arg.name.as_deref() == Some("_id"))
                    {
                        return Err(DslError::new(
                            "S001: _id: names a chain element, and a 'read()' or 'read3d()' passed as a value is not one",
                            &id_arg.loc,
                        ));
                    }
                }
                if !scope.expanding.insert(name.clone()) {
                    return Err(DslError::new(
                        format!("Circular effect binding '{name}'"),
                        loc,
                    ));
                }
                let call = DslCall {
                    name: name.clone(),
                    args: Vec::new(),
                    arg_mode: None,
                    namespace: None,
                    loc: loc.clone(),
                };
                let result = scope.compile_inline_chain(&DslChain {
                    calls: vec![DslChainElement::Call(call)],
                    loc: loc.clone(),
                });
                scope.expanding.remove(name);
                result
            }
            Some(Binding::Partial(_)) => Err(DslError::new(
                format!("Effect partial {name:?} cannot be used as a value"),
                loc,
            )),
            // An effect alias used as a value stays the effect's bare name.
            Some(Binding::Alias(alias)) => Ok(Evaluated::Identifier(alias.clone())),
            Some(_) => {
                // A value binding resolves lazily at its first use. A name
                // declared by a later let is pending here and reading it
                // reports S003, as upstream does.
                if resolving.contains(name) {
                    let mut chain = resolving.to_vec();
                    chain.push(name.clone());
                    return Err(DslError::new(
                        format!("Automation cycle detected: {}", chain.join(" -> ")),
                        loc,
                    ));
                }
                let (expr, key, seed) = match scope.bound(name, loc) {
                    Some(Binding::Value {
                        expr, key, seed, ..
                    }) => (expr.clone(), key.clone(), *seed),
                    _ => unreachable!("only value bindings reach lazy resolution"),
                };
                let mut next_resolving = resolving.to_vec();
                next_resolving.push(name.clone());
                let previous = scope.value_key.replace(key);
                let previous_seed = std::mem::replace(&mut scope.seed, seed);
                let value = evaluate_value(&expr, scope, osc_depth, &next_resolving);
                scope.seed = previous_seed;
                scope.value_key = previous;
                let value = value?;
                if let Some(Binding::Value {
                    resolved,
                    value: bound,
                    ..
                }) = scope.bindings.get_mut(name)
                {
                    *resolved = true;
                    *bound = Some(value.clone());
                }
                Ok(value)
            }
            None => {
                if scope
                    .pending_names
                    .as_ref()
                    .is_some_and(|pending| pending.contains(name))
                {
                    return Err(DslError::new(
                        format!("S003: Variable used before assignment: '{name}'"),
                        loc,
                    ));
                }
                Ok(Evaluated::Identifier(name.clone()))
            }
        },
        DslValue::Vector { width, values, loc } => {
            let values = values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    random::child(value, scope, 0, resolving, &format!("c{index}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            // The constructor keeps every component: a vec3 parameter accepts an
            // `osc(...)` binding and resolves it at run time (lang/validator.js
            // vec3 branch: `compileAutomationDescriptor(arg)`), and the vec2,
            // vec4 and color branches report a component that is not a number as
            // S002 and substitute 0. The parameter decides which applies, so
            // only the component count is checked here.
            if values.len() != *width {
                return Err(DslError::new(
                    format!("vec{width} requires {width} numeric values"),
                    loc,
                ));
            }
            Ok(Evaluated::Vector {
                width: *width,
                values,
            })
        }
        DslValue::Unary {
            operator,
            argument,
            loc,
        } => {
            let Evaluated::Number(value) = random::child(argument, scope, 0, resolving, "o0")?
            else {
                return Err(DslError::new("Unary arithmetic requires a number", loc));
            };
            Ok(Evaluated::Number(if operator == "-" {
                -value
            } else {
                value
            }))
        }
        DslValue::Binary {
            operator,
            left,
            right,
            loc,
        } => {
            let (Evaluated::Number(left), Evaluated::Number(right)) = (
                random::child(left, scope, 0, resolving, "o0")?,
                random::child(right, scope, 0, resolving, "o1")?,
            ) else {
                return Err(DslError::new("Arithmetic requires numeric values", loc));
            };
            Ok(Evaluated::Number(match operator.as_str() {
                "+" => left + right,
                "-" => left - right,
                "*" => left * right,
                "/" => left / right,
                // Truncating f64 remainder, matching the scalar path in
                // `state.rs`; `x % 0` is NaN, not a panic.
                "%" => left % right,
                _ => left / right,
            }))
        }
        // Upstream parses `osc(...)`, `midi(...)` and `audio(...)` as automation
        // value calls. The CPU port has no live MIDI or audio input, so midi()
        // and audio() warn and leave their consumers' offline defaults in
        // place.
        DslValue::Call(call) if matches!(call.name.as_str(), "osc" | "midi" | "audio") => {
            compile_automation_call(call, scope, osc_depth, resolving)
        }
        DslValue::Call(call) if draws::is_random(&call.name) => {
            random::resolve(call, scope, osc_depth, resolving)
        }
        DslValue::Call(call) => Err(DslError::new(
            "Effect call cannot be used as a value",
            &call.loc,
        )),
        // A chain in an argument compiles to a hidden surface. Outside argument
        // resolution (a `let` value) a chain is not a usable value.
        DslValue::Chain(chain) => match scope.pending {
            Some(_) => scope.compile_inline_chain(chain),
            None => Err(DslError::new("Unsupported DSL value Chain", &chain.loc)),
        },
    }
}

fn merge_args(stored: &DslCall, call: &DslCall) -> Result<DslCall, DslError> {
    if stored.arg_mode.is_none() {
        return Ok(DslCall {
            name: stored.name.clone(),
            args: call.args.clone(),
            arg_mode: call.arg_mode.clone(),
            namespace: call.namespace.clone(),
            loc: call.loc.clone(),
        });
    }
    if call.arg_mode.is_none() {
        let mut retained = stored.clone();
        retained.loc = call.loc.clone();
        return Ok(retained);
    }
    if stored.arg_mode != call.arg_mode {
        return Err(DslError::new(
            "Partial and call arguments must use the same named or positional form",
            &call.loc,
        ));
    }
    if stored.arg_mode.as_deref() == Some("positional") {
        let mut args = stored.args.clone();
        args.extend(call.args.clone());
        return Ok(DslCall {
            name: stored.name.clone(),
            args,
            arg_mode: stored.arg_mode.clone(),
            namespace: call.namespace.clone(),
            loc: call.loc.clone(),
        });
    }
    let mut args = stored.args.clone();
    for replacement in &call.args {
        if let Some(existing) = args
            .iter_mut()
            .find(|argument| argument.name == replacement.name)
        {
            *existing = replacement.clone();
        } else {
            args.push(replacement.clone());
        }
    }
    Ok(DslCall {
        name: stored.name.clone(),
        args,
        arg_mode: Some("named".into()),
        namespace: call.namespace.clone(),
        loc: call.loc.clone(),
    })
}

fn merge_partial(stored: &DslCall, call: &DslCall) -> Result<DslCall, DslError> {
    // A `from(ns, ...)` namespace on the call site wins over one stored in the
    // partial, as in upstream's resolveCall.
    let mut merged = merge_args(stored, call)?;
    merged.namespace = call.namespace.clone().or_else(|| stored.namespace.clone());
    Ok(merged)
}

// `read3d(vol, geo)` and `write3d(vol, geo)` take two positional references:
// identifiers such as vol0 and geo0, or surface references (upstream
// parseWriteCall and the validator's Read3D handling).
// A volume or geometry name is either a surface reference (already checked to
// be o0 through o7) or a plain identifier. Prototype-like keys are not storage
// names: rejecting them here keeps `write3d(__proto__, geo0)` from installing a
// surface under an inherited key instead of failing at the call.
fn is_volume_name(name: &str) -> bool {
    !name.contains('.') && !matches!(name, "__proto__" | "constructor" | "prototype")
}

fn volume_references(call: &DslCall) -> Option<(String, String)> {
    if call.args.len() != 2 || call.args.iter().any(|arg| arg.name.is_some()) {
        return None;
    }
    let mut names = Vec::new();
    for argument in &call.args {
        match &argument.value {
            DslValue::Surface(surface) if is_volume_name(&surface.name) => {
                names.push(surface.name.clone());
            }
            DslValue::Identifier { name, .. } if is_volume_name(name) => names.push(name.clone()),
            _ => return None,
        }
    }
    Some((names.remove(0), names.remove(0)))
}

fn read3d_references(call: &DslCall) -> Option<(String, String)> {
    if call.arg_mode.as_deref() == Some("named") {
        let named = call
            .args
            .iter()
            .filter_map(|argument| {
                argument
                    .name
                    .as_deref()
                    .map(|name| (name.to_owned(), argument.clone()))
            })
            .collect::<BTreeMap<String, DslArgument>>();
        let mut tex3d = named.get("tex3d")?.clone();
        tex3d.name = None;
        let mut geo = named.get("geo")?.clone();
        geo.name = None;
        return volume_references(&DslCall {
            name: String::new(),
            args: vec![tex3d, geo],
            arg_mode: Some("positional".into()),
            namespace: None,
            loc: call.loc.clone(),
        });
    }
    volume_references(call)
}

fn one_surface_argument(
    args: &[ResolvedArgument],
    loc: &Location,
    message: &str,
) -> Result<String, DslError> {
    if args.len() != 1 {
        return Err(DslError::new(message, loc));
    }
    let Evaluated::Surface(surface) = &args[0].value else {
        return Err(DslError::new(message, loc));
    };
    Ok(surface.name.clone())
}

struct NormalizedArguments {
    params: BTreeMap<String, ParamValue>,
    surface_params: BTreeMap<String, SurfaceBinding>,
    explicit_params: Vec<String>,
}

fn member_enum_root(spec: &ParameterSpec) -> Option<&str> {
    if spec.parameter_type != "member" {
        return None;
    }
    if let Some(path) = spec
        .metadata
        .get("enum")
        .or_else(|| spec.metadata.get("enumPath"))
        .and_then(JsonValue::as_str)
    {
        return path.split('.').next().filter(|root| !root.is_empty());
    }
    spec.default
        .as_str()
        .and_then(|text| text.split_once('.').map(|(root, _)| root))
        .filter(|root| !root.is_empty())
}

#[allow(clippy::too_many_arguments)]
fn normalize_arguments(
    effect_id: &str,
    call_name: &str,
    definition: &EffectDefinition,
    args: &[ResolvedArgument],
    bindings: &BTreeMap<String, Binding>,
    diagnostics: &mut Vec<DslDiagnostic>,
    legacy_1x: bool,
    loc: &Location,
) -> Result<NormalizedArguments, DslError> {
    let mut params = BTreeMap::new();
    let mut surface_params = BTreeMap::new();
    let site = ArgumentSite {
        call: call_name,
        legacy_1x,
        loc,
    };
    for name in &definition.param_names {
        let spec = &definition.params[name];
        if member_enum_root(spec).is_some_and(|root| bindings.contains_key(root)) {
            diagnostics.extend(apply_parameter(
                name,
                spec,
                Evaluated::Number(0.0),
                &mut params,
                &mut surface_params,
                &site,
            )?);
            continue;
        }
        if let Some(value) = json_default(&spec.default) {
            diagnostics.extend(apply_parameter(
                name,
                spec,
                value,
                &mut params,
                &mut surface_params,
                &site,
            )?);
        }
    }
    let mut explicit_params = Vec::new();
    let mut explicit_seen = BTreeSet::new();
    // Canonical names supplied explicitly by named arguments: an alias never
    // overrides an explicitly supplied canonical name; the canonical name wins.
    let canonical_supplied = args
        .iter()
        .filter_map(|argument| {
            let name = argument.name.as_ref()?;
            if matches!(argument.value, Evaluated::Undefined) {
                return None;
            }
            Some(name.clone())
        })
        .collect::<std::collections::BTreeSet<_>>();
    let mut warned_aliases = BTreeSet::new();
    for (index, argument) in args.iter().enumerate() {
        let supplied_name = argument
            .name
            .clone()
            .or_else(|| definition.param_names.get(index).cloned());
        let resolved_name = supplied_name.as_ref().and_then(|supplied| {
            definition
                .param_aliases
                .as_ref()
                .and_then(|aliases| aliases.get(supplied).cloned())
                .or_else(|| Some(supplied.clone()))
        });
        let Some(name) = resolved_name
            .as_ref()
            .filter(|name| definition.params.contains_key(*name))
            .cloned()
        else {
            let bad = supplied_name.unwrap_or_else(|| format!("argument {}", index + 1));
            let accepted = definition.param_names.join(", ");
            return Err(DslError::new(
                format!("Unknown parameter {bad:?} for {effect_id}; accepted: {accepted}"),
                loc,
            ));
        };
        // Deprecated aliases resolve exactly as upstream's resolveParamAliases:
        // an alias migrates its value to the canonical name, and every alias
        // name warns once per call, as upstream's S007 diagnostic does.
        if let Some(supplied) = &supplied_name {
            if supplied != &name
                && !matches!(argument.value, Evaluated::Undefined)
                && warned_aliases.insert(supplied.clone())
            {
                let message = format!(
                    "param '{}' is deprecated, use '{}' instead. Aliases will be removed on 2028-06-01.",
                    supplied, name
                );
                eprintln!("{message}");
                diagnostics.push(DslDiagnostic {
                    code: "S007".into(),
                    severity: "warning".into(),
                    message,
                    loc: argument.loc.clone(),
                });
            }
        }
        // A midi()/audio() value is undefined in CPU ports: skip it so the
        // parameter keeps its declared default, as upstream's parameter loop
        // skips undefined arguments.
        if matches!(argument.value, Evaluated::Undefined) {
            continue;
        }
        if supplied_name != Some(name.clone()) && canonical_supplied.contains(&name) {
            continue;
        }
        let spec = &definition.params[&name];
        let mut value = argument.value.clone();
        if argument.from_enum_identifier
            && member_enum_root(spec).is_some_and(|root| bindings.contains_key(root))
        {
            if let Evaluated::Identifier(ref text) = value {
                let key = text.rsplit('.').next().unwrap_or(text);
                let is_known_choice = spec
                    .metadata
                    .get("choices")
                    .and_then(JsonValue::as_object)
                    .is_none_or(|choices| choices.contains_key(key));
                if is_known_choice {
                    value = Evaluated::Number(0.0);
                }
            }
        }
        diagnostics.extend(apply_parameter(
            &name,
            spec,
            value,
            &mut params,
            &mut surface_params,
            &ArgumentSite {
                call: call_name,
                legacy_1x,
                loc: &argument.loc,
            },
        )?);
        if explicit_seen.insert(name.clone()) {
            explicit_params.push(name);
        }
    }
    for name in &definition.param_names {
        let parameter_type = definition.params[name].parameter_type.as_str();
        let present = if matches!(parameter_type, "surface") {
            surface_params.contains_key(name)
                || definition.params[name].default == JsonValue::String("none".into())
                || definition.params[name].default.is_null()
        } else {
            params.contains_key(name)
        };
        if !present {
            return Err(DslError::new(
                format!("Missing required parameter {name:?} for {effect_id}"),
                loc,
            ));
        }
    }
    Ok(NormalizedArguments {
        params,
        surface_params,
        explicit_params,
    })
}

// The default components of a vector-like parameter: an array default as
// written, or a hex color default decoded the way a supplied hex string is.
fn default_components(spec: &ParameterSpec) -> Option<Vec<f32>> {
    match json_default(&spec.default) {
        Some(Evaluated::Array(defaults)) => Some(
            defaults
                .into_iter()
                .map(|value| match value {
                    Evaluated::Number(value) => value as f32,
                    _ => 0.0,
                })
                .collect(),
        ),
        Some(Evaluated::DefaultString(value)) if value.starts_with('#') => decode_hex_color(&value)
            .ok()
            .map(|values| values.into_iter().map(|value| value as f32).collect()),
        _ => None,
    }
}

// Where an argument is written: the call name its message names, and the
// edition and location that decide how the argument is read.
struct ArgumentSite<'a> {
    call: &'a str,
    legacy_1x: bool,
    loc: &'a Location,
}

// Upstream reports a component that is not a number as S002 and keeps the
// value's other components (lang/validator.js vec2/vec3/vec4/color branches:
// `pushDiag('S002', arg, `Argument out of range for …`)` then `value.push(0)`).
fn out_of_range_argument(site: &ArgumentSite<'_>, name: &str) -> DslDiagnostic {
    DslDiagnostic {
        code: "S002".into(),
        severity: "warning".into(),
        message: format!("Argument out of range for '{name}' in {}()", site.call),
        loc: site.loc.clone(),
    }
}

// Upstream's array-literal branch reports an element that is not a number as
// S002 and substitutes 0 for that element (lang/validator.js:
// `Array element must be a number for '<name>' in <call>()`).
fn array_element_argument(site: &ArgumentSite<'_>, name: &str) -> DslDiagnostic {
    DslDiagnostic {
        code: "S002".into(),
        severity: "warning".into(),
        message: format!(
            "Array element must be a number for '{name}' in {}()",
            site.call
        ),
        loc: site.loc.clone(),
    }
}

// A `vecN(...)` constructor applies to the vector parameter of the same width,
// and to a color parameter of width 3 or 4, as upstream's validator branches
// do. Any other pairing is read as a plain value.
fn constructor_width_matches(spec: &ParameterSpec, width: usize) -> bool {
    match spec.parameter_type.as_str() {
        "color" => matches!(width, 3 | 4),
        "vec2" => width == 2,
        "vec3" => width == 3,
        "vec4" => width == 4,
        _ => false,
    }
}

// Upstream reports each non-finite argument as S002 and keeps going
// (lang/validator.js, lang/diagnostics.js: `S002: { severity: 'warning' }`).
fn non_finite_argument(site: &ArgumentSite<'_>, name: &str, value: f64) -> DslDiagnostic {
    DslDiagnostic {
        code: "S002".into(),
        severity: "warning".into(),
        message: format!(
            "Argument out of range for '{name}' in {}() (got {}, requires a finite number)",
            site.call,
            js_number(value)
        ),
        loc: site.loc.clone(),
    }
}

// Upstream reports a numeric argument it clamped with S002 and keeps the
// clamped value (lang/validator.js: `pushDiag('S002', … '', got …, clamped to …)`).
fn clamped_argument(site: &ArgumentSite<'_>, name: &str, got: f64, clamped: f64) -> DslDiagnostic {
    DslDiagnostic {
        code: "S002".into(),
        severity: "warning".into(),
        message: format!(
            "Argument out of range for '{name}' in {}() (got {}, clamped to {})",
            site.call,
            js_number(got),
            js_number(clamped)
        ),
        loc: site.loc.clone(),
    }
}

// Upstream reports an unusable integer argument as S016 and keeps the declared
// default (lang/validator.js, lang/diagnostics.js: `S016: { severity: 'error' }`).
fn integer_argument(site: &ArgumentSite<'_>, name: &str, value: f64) -> DslDiagnostic {
    let message = if value.is_finite() {
        format!(
            "Integer parameter '{name}' in {}() must round to an exact integer within |value| < {DISCRETE_INT_LIMIT} (got {})",
            site.call,
            js_number(value)
        )
    } else {
        format!(
            "Integer parameter '{name}' in {}() requires a finite number (got {})",
            site.call,
            js_number(value)
        )
    };
    DslDiagnostic {
        code: "S016".into(),
        severity: "error".into(),
        message,
        loc: site.loc.clone(),
    }
}

// JavaScript's number text for the values Rust prints differently, so the
// message reads as the source message does.
fn js_number(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value == f64::INFINITY {
        "Infinity".into()
    } else if value == f64::NEG_INFINITY {
        "-Infinity".into()
    } else {
        format!("{value}")
    }
}

fn json_default(value: &JsonValue) -> Option<Evaluated> {
    match value {
        JsonValue::Null => None,
        JsonValue::Bool(value) => Some(Evaluated::Bool(*value)),
        JsonValue::Number(value) => value.as_f64().map(Evaluated::Number),
        JsonValue::String(value) => Some(Evaluated::DefaultString(value.clone())),
        JsonValue::Array(values) => Some(Evaluated::Array(
            values.iter().filter_map(json_default).collect(),
        )),
        JsonValue::Object(_) => None,
    }
}

// A float parameter may declare inline choices (the `rotation` parameter of the
// palette filters). Upstream's validator resolves a bare identifier against
// them and its unparser writes the choice name, so they resolve here as for
// `int`.
fn float_choice_value(
    name: &str,
    spec: &ParameterSpec,
    value: Evaluated,
    loc: &Location,
) -> Result<Evaluated, DslError> {
    if matches!(value, Evaluated::String(_)) {
        return Err(DslError::new(
            format!("String literal not allowed for numeric parameter {name:?}"),
            loc,
        ));
    }
    let (Evaluated::Identifier(text) | Evaluated::DefaultString(text)) = &value else {
        return Ok(value);
    };
    let Some(choices) = spec.metadata.get("choices").and_then(JsonValue::as_object) else {
        return Ok(value);
    };
    let key = text.rsplit('.').next().unwrap_or(text);
    match choices.get(key).and_then(JsonValue::as_f64) {
        Some(number) => Ok(Evaluated::Number(number)),
        None => Err(DslError::new(
            format!("Parameter {name:?} has invalid enum value {text:?}"),
            loc,
        )),
    }
}

fn apply_parameter(
    name: &str,
    spec: &ParameterSpec,
    value: Evaluated,
    params: &mut BTreeMap<String, ParamValue>,
    surfaces: &mut BTreeMap<String, SurfaceBinding>,
    site: &ArgumentSite<'_>,
) -> Result<Vec<DslDiagnostic>, DslError> {
    let loc = site.loc;
    let fail = |message: String| DslError::new(format!("Parameter {name:?} {message}"), loc);
    // A non-finite argument is a diagnostic, not a compile failure, so the
    // caller records one warning per argument and the program keeps its
    // parameter's default.
    let mut reported: Vec<DslDiagnostic> = Vec::new();
    // An `osc(...)` automation value (numeric params only, matching upstream's
    // uniformSpecs contract) is kept as-is here and resolved to a concrete
    // number per render in the renderer; static values validate as before.
    if let Evaluated::State(state) = &value {
        params.insert(name.into(), ParamValue::State(state.clone()));
        return Ok(reported);
    }
    if let Evaluated::Automation(descriptor) = &value {
        if matches!(spec.parameter_type.as_str(), "float" | "int") {
            params.insert(name.into(), ParamValue::Automation(descriptor.clone()));
            return Ok(reported);
        }
    }
    match spec.parameter_type.as_str() {
        "surface" => match value {
            Evaluated::Identifier(value) | Evaluated::DefaultString(value) if value == "none" => {
                surfaces.remove(name);
            }
            Evaluated::Identifier(value) | Evaluated::DefaultString(value)
                if value == "inputTex" =>
            {
                surfaces.insert(name.into(), SurfaceBinding::Current);
            }
            Evaluated::Surface(surface) => {
                surfaces.insert(name.into(), SurfaceBinding::Surface(surface.name));
            }
            Evaluated::String(_) => {
                return Err(fail("does not allow a string literal".into()));
            }
            _ => return Err(fail("must be a surface reference".into())),
        },
        "float" => {
            // The DSL retains bracket literals on scalar parameters. The
            // scalar uniform is resolved separately when a frame is bound.
            if !site.legacy_1x {
                if let Evaluated::Array(items) = value {
                    let mut components = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            Evaluated::Number(x) if (x as f32).is_finite() => {
                                components.push(x as f32)
                            }
                            Evaluated::Number(_) => {
                                return Err(fail("must be a finite number".into()));
                            }
                            _ => {
                                reported.push(array_element_argument(site, name));
                                components.push(0.0);
                            }
                        }
                    }
                    params.insert(name.into(), ParamValue::Vector(components));
                    return Ok(reported);
                }
            }
            let value = match float_choice_value(name, spec, value, loc)? {
                Evaluated::Bool(flag) if !site.legacy_1x => {
                    Evaluated::Number(if flag { 1.0 } else { 0.0 })
                }
                value => value,
            };
            let Evaluated::Number(value) = value else {
                return Err(fail("must be a finite number".into()));
            };
            // Upstream's validator reports a non-finite argument and restores
            // the parameter's finite default instead of failing the program
            // (lang/validator.js: `!Number.isFinite(raw)` -> `value = def.default`).
            let value = if value.is_finite() {
                value
            } else {
                reported.push(non_finite_argument(site, name, value));
                match json_default(&spec.default) {
                    Some(Evaluated::Number(default)) => default,
                    _ => return Err(fail("must be a finite number".into())),
                }
            };
            let mut bounded = value;
            if let Some(minimum) = spec.metadata.get("min").and_then(JsonValue::as_f64) {
                bounded = bounded.max(minimum);
            }
            if let Some(maximum) = spec.metadata.get("max").and_then(JsonValue::as_f64) {
                bounded = bounded.min(maximum);
            }
            if bounded != value {
                reported.push(clamped_argument(site, name, value, bounded));
            }
            let value = bounded;
            validate_parameter_number(name, spec, value, false)
                .map_err(|message| DslError::new(message, loc))?;
            let value = value as f32;
            if !value.is_finite() {
                return Err(fail("must be representable as a finite f32 number".into()));
            }
            params.insert(name.into(), ParamValue::Float(value));
        }
        "int" | "enum" | "member" | "palette" => {
            let value = match value {
                Evaluated::Number(number)
                    if !number.is_finite() && spec.parameter_type == "palette" =>
                {
                    // Upstream applies the warning-and-default rule to every
                    // numeric parameter whose type is not `int`, and a palette
                    // index is the one such type here; a member parameter takes
                    // a number with no finite check.
                    reported.push(non_finite_argument(site, name, number));
                    match json_default(&spec.default) {
                        Some(default) => default,
                        None => return Err(fail("must be a finite number".into())),
                    }
                }
                value => value,
            };
            // Upstream admits a Boolean where an integer is expected and reads
            // it as 1 or 0 (lang/validator.js: `node.type === 'Boolean' ?
            // (node.value ? 1 : 0) : node.value`).
            let value = match value {
                Evaluated::Bool(flag) if spec.parameter_type == "int" => {
                    Evaluated::Number(if flag { 1.0 } else { 0.0 })
                }
                value => value,
            };
            let raw_number = match &value {
                Evaluated::Number(number) => Some(*number),
                _ => None,
            };
            let integer = match enum_or_integer(name, spec, value, site.legacy_1x, loc) {
                Ok(integer) => integer,
                Err(error) => {
                    // Upstream reports an unusable integer argument as S016 and
                    // restores the declared default instead of stopping
                    // (lang/validator.js: `pushDiag('S016', ...)` then
                    // `value = def.default`).
                    let Some(raw) = raw_number else {
                        return Err(error);
                    };
                    if spec.parameter_type != "int" || site.legacy_1x {
                        return Err(error);
                    }
                    reported.push(integer_argument(site, name, raw));
                    match json_default(&spec.default) {
                        Some(Evaluated::Number(default)) => default as i32,
                        _ => return Err(error),
                    }
                }
            };
            validate_parameter_number(name, spec, f64::from(integer), true)
                .map_err(|message| DslError::new(message, loc))?;
            // Upstream reports an integer argument it had to clamp with S002,
            // naming the rounded value and the clamped value
            // (lang/validator.js: `coerced.outOfRange` -> `pushDiag('S002', …)`).
            if spec.parameter_type == "int" && !site.legacy_1x {
                if let Some(raw) = raw_number {
                    let rounded = crate::automation::math_round(raw);
                    if rounded.is_finite() && rounded.abs() < DISCRETE_INT_LIMIT {
                        let clamped = f64::from(integer);
                        if clamped != rounded {
                            reported.push(clamped_argument(site, name, rounded, clamped));
                        }
                    }
                }
            }
            params.insert(name.into(), ParamValue::Int(integer));
        }
        "bool" | "boolean" => {
            let value = match value {
                Evaluated::Bool(value) => value,
                Evaluated::Number(value) if !site.legacy_1x => value != 0.0,
                _ => return Err(fail("must be boolean".into())),
            };
            params.insert(name.into(), ParamValue::Bool(value));
        }
        "color" | "vec2" | "vec3" | "vec4" | "mat3" => {
            if matches!(value, Evaluated::String(_)) {
                return Err(fail(format!(
                    "does not allow a string literal for {} parameter",
                    spec.parameter_type
                )));
            }
            let value = match value {
                Evaluated::DefaultString(value)
                    if spec.parameter_type == "color" && value.starts_with('#') =>
                {
                    Evaluated::Array(
                        decode_hex_color(&value)
                            .map_err(fail)?
                            .into_iter()
                            .map(Evaluated::Number)
                            .collect(),
                    )
                }
                value => value,
            };
            // A `vecN(...)` constructor keeps its components apart from an
            // array literal: a vec3 parameter accepts an `osc(...)` binding in
            // any component and resolves it per frame, and every other
            // vector-like parameter reports a component that is not a number
            // with S002 and substitutes 0 (lang/validator.js vec2/vec3/vec4
            // and color constructor branches).
            match value {
                Evaluated::Vector { width, values } if constructor_width_matches(spec, width) => {
                    let mut bound: Vec<VectorComponent> = Vec::with_capacity(values.len());
                    let mut has_automation = false;
                    let mut non_finite = Vec::new();
                    for value in values {
                        match value {
                            Evaluated::Number(value) if value.is_finite() => {
                                let value = value as f32;
                                if !value.is_finite() {
                                    return Err(fail(format!(
                                        "must be representable as a finite {}",
                                        spec.parameter_type
                                    )));
                                }
                                bound.push(VectorComponent::Number(value));
                            }
                            Evaluated::Number(value) => non_finite.push(value),
                            // The pinned authority binds an `osc(...)` component
                            // only on a vec3 parameter. Its vec2 and vec4
                            // constructor branches report any component that is
                            // not a number as S002 and substitute 0
                            // (lang/validator.js vec2/vec4 branches).
                            Evaluated::Automation(descriptor) if spec.parameter_type == "vec3" => {
                                has_automation = true;
                                bound.push(VectorComponent::Automation(descriptor));
                            }
                            _ => {
                                reported.push(out_of_range_argument(site, name));
                                bound.push(VectorComponent::Number(0.0));
                            }
                        }
                    }
                    if !non_finite.is_empty() {
                        // A non-finite component restores the whole declared
                        // default, as the array-literal path below does.
                        for value in non_finite {
                            reported.push(non_finite_argument(site, name, value));
                        }
                        let Some(defaults) = default_components(spec) else {
                            return Err(fail(format!("must be a {}", spec.parameter_type)));
                        };
                        validate_parameter_vector(name, spec, &defaults)
                            .map_err(|message| DslError::new(message, loc))?;
                        params.insert(name.into(), ParamValue::Vector(defaults));
                        return Ok(reported);
                    }
                    let components = bound
                        .iter()
                        .map(|component| match component {
                            VectorComponent::Number(value) => *value,
                            VectorComponent::Automation(_) => 0.0,
                        })
                        .collect::<Vec<_>>();
                    if let Err(message) = validate_parameter_vector(name, spec, &components) {
                        return Err(DslError::new(message, loc));
                    }
                    params.insert(
                        name.into(),
                        if has_automation {
                            ParamValue::BoundVector(bound)
                        } else {
                            ParamValue::Vector(components)
                        },
                    );
                    return Ok(reported);
                }
                Evaluated::Array(values) => {
                    let mut non_finite = Vec::new();
                    let mut components = Vec::with_capacity(values.len());
                    for value in values {
                        match value {
                            Evaluated::Number(value) if value.is_finite() => {
                                let value = value as f32;
                                if !value.is_finite() {
                                    return Err(fail(format!(
                                        "must be representable as a finite {}",
                                        spec.parameter_type
                                    )));
                                }
                                components.push(value);
                            }
                            Evaluated::Number(value) => non_finite.push(value),
                            // Upstream substitutes 0 for an array element that
                            // is not a number and reports S002
                            // (lang/validator.js array-literal branch: `Array
                            // element must be a number for …`).
                            _ => {
                                reported.push(array_element_argument(site, name));
                                components.push(0.0);
                            }
                        }
                    }
                    if !non_finite.is_empty() {
                        // Upstream's validator reports every non-finite
                        // component and restores the parameter's default
                        // components, which its authoring tools guarantee to
                        // be finite. A color default may be written as a hex
                        // string, as the supplied-value path above already
                        // handles.
                        for value in non_finite {
                            reported.push(non_finite_argument(site, name, value));
                        }
                        match default_components(spec) {
                            Some(defaults) => components = defaults,
                            None => {
                                return Err(fail(format!("must be a {}", spec.parameter_type)));
                            }
                        }
                    }
                    // Upstream restores a color's declared default with S002
                    // when the value is not a color at all, which reaches this
                    // point as a component list the catalog rejects
                    // (lang/validator.js color branch: `value = def.default`).
                    if let Err(message) = validate_parameter_vector(name, spec, &components) {
                        if spec.parameter_type != "color" {
                            return Err(DslError::new(message, loc));
                        }
                        reported.push(DslDiagnostic {
                            code: "S002".into(),
                            severity: "warning".into(),
                            message: format!(
                                "Argument out of range for '{name}' in {}()",
                                site.call
                            ),
                            loc: loc.clone(),
                        });
                        let Some(defaults) = default_components(spec) else {
                            return Err(DslError::new(message, loc));
                        };
                        validate_parameter_vector(name, spec, &defaults)
                            .map_err(|message| DslError::new(message, loc))?;
                        params.insert(name.into(), ParamValue::Vector(defaults));
                        return Ok(reported);
                    }
                    params.insert(name.into(), ParamValue::Vector(components));
                    return Ok(reported);
                }
                // A constructor of another width is a plain component list,
                // which a non-color parameter rejects as before.
                Evaluated::Vector { values, .. } if spec.parameter_type != "color" => {
                    let components = values
                        .into_iter()
                        .map(|value| match value {
                            Evaluated::Number(value) => value as f32,
                            _ => 0.0,
                        })
                        .collect::<Vec<_>>();
                    if let Err(message) = validate_parameter_vector(name, spec, &components) {
                        return Err(DslError::new(message, loc));
                    }
                }
                _ => {}
            }
            // Anything else is not a vector value. Upstream reports a color
            // parameter given anything other than a color with S002 and
            // restores the declared default (lang/validator.js:
            // `pushDiag('S002', node, …)` then `value = def.default`).
            if spec.parameter_type != "color" {
                return Err(fail(format!("must be a {}", spec.parameter_type)));
            }
            reported.push(DslDiagnostic {
                code: "S002".into(),
                severity: "warning".into(),
                message: format!("Argument out of range for '{name}' in {}()", site.call),
                loc: loc.clone(),
            });
            let Some(defaults) = default_components(spec) else {
                return Err(fail("must be a color".into()));
            };
            validate_parameter_vector(name, spec, &defaults)
                .map_err(|message| DslError::new(message, loc))?;
            params.insert(name.into(), ParamValue::Vector(defaults));
        }
        "string" => match value {
            Evaluated::String(value) | Evaluated::DefaultString(value) => {
                let normalized = resolve_string_choice(name, spec, &value)
                    .map_err(|message| DslError::new(message, loc))?;
                params.insert(name.into(), ParamValue::String(normalized));
            }
            // Upstream admits only a bare choice key here: a dotted name
            // is a member expression, which a string parameter refuses.
            Evaluated::Identifier(value) => {
                let Some(choices) = spec.metadata.get("choices").and_then(JsonValue::as_object)
                else {
                    return Err(fail("requires a quoted string literal".into()));
                };
                if value.contains('.') {
                    return Err(fail("requires a quoted string literal".into()));
                }
                let Some(mapped) = choices.get(value.as_str()).and_then(JsonValue::as_str) else {
                    return Err(fail(format!("has invalid choice {value:?}")));
                };
                params.insert(name.into(), ParamValue::String(mapped.to_owned()));
            }
            _ => return Err(fail("must be a string".into())),
        },
        "volume" | "geometry" => {
            let (Evaluated::Identifier(value) | Evaluated::DefaultString(value)) = value else {
                return Err(fail(format!("must be a {} reference", spec.parameter_type)));
            };
            if value.is_empty() {
                return Err(fail(format!("must be a {} reference", spec.parameter_type)));
            }
            params.insert(name.into(), ParamValue::String(value));
        }
        other => return Err(fail(format!("has unsupported type {other:?}"))),
    }
    Ok(reported)
}

fn decode_hex_color(value: &str) -> Result<Vec<f64>, String> {
    let mut digits = value.trim_start_matches('#').to_owned();
    if matches!(digits.len(), 3 | 4) {
        digits = digits.chars().flat_map(|digit| [digit, digit]).collect();
    }
    if !matches!(digits.len(), 6 | 8) {
        return Err(format!("has invalid color default {value:?}"));
    }
    (0..digits.len() / 2)
        .map(|index| {
            u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16)
                .map(|byte| f64::from(byte) / 255.0)
                .map_err(|_| format!("has invalid color default {value:?}"))
        })
        .collect()
}

fn enum_or_integer(
    name: &str,
    spec: &ParameterSpec,
    value: Evaluated,
    legacy_1x: bool,
    loc: &Location,
) -> Result<i32, DslError> {
    if matches!(value, Evaluated::String(_)) {
        return Err(DslError::new(
            format!("String literal not allowed for parameter {name:?}"),
            loc,
        ));
    }
    if let Evaluated::Identifier(value) | Evaluated::DefaultString(value) = value {
        let key = value.rsplit('.').next().unwrap_or(&value);
        let choices = spec.metadata.get("choices").and_then(JsonValue::as_object);
        if choices.is_none() && spec.parameter_type == "member" {
            return Ok(0);
        }
        let selected = choices
            .and_then(|choices| choices.get(key))
            .and_then(JsonValue::as_i64)
            .ok_or_else(|| {
                DslError::new(
                    format!("Parameter {name:?} has invalid enum value {value:?}"),
                    loc,
                )
            })?;
        return Ok(selected as i32);
    }
    let Evaluated::Number(value) = value else {
        return Err(DslError::new(
            format!("Parameter {name:?} must be an integer"),
            loc,
        ));
    };
    if spec.parameter_type == "int" && !legacy_1x {
        let min = spec.metadata.get("min").and_then(JsonValue::as_f64);
        let max = spec.metadata.get("max").and_then(JsonValue::as_f64);
        return coerce_discrete_int(name, value, min, max, true, false)
            .map_err(|message| DslError::new(message, loc));
    }
    if !value.is_finite()
        || value.fract() != 0.0
        || value < i32::MIN as f64
        || value > i32::MAX as f64
    {
        return Err(DslError::new(
            format!("Parameter {name:?} must be an integer"),
            loc,
        ));
    }
    Ok(value as i32)
}

// --- osc(), midi() and audio() value calls ------------------------------------
//
// Only `osc(...)` compiles to a live automation value. MIDI and audio input are
// unsupported in CPU ports: their value calls warn and resolve to nothing, so
// consumers keep their offline defaults.

// Mirrors upstream std_enums.js oscKind (sine..noise2d; noise/noise1d alias
// kind 5, noise2d is the two-stage periodic noise added upstream at eabb537e).
const OSC_KIND_VALUES: [(i32, &str); 8] = [
    (0, "sine"),
    (1, "tri"),
    (2, "saw"),
    (3, "sawInv"),
    (4, "square"),
    (5, "noise"),
    (5, "noise1d"),
    (6, "noise2d"),
];

const OSC_PARAM_ORDER: [&str; 6] = ["type", "min", "max", "speed", "offset", "seed"];

// The parser distinguishes the oscillator value from a regular effect call
// by its parameter names or a written oscKind member in the first position.
fn is_oscillator_value(call: &DslCall) -> bool {
    call.name == "osc"
        && call.args.iter().all(|arg| arg.name.as_ref().is_none_or(|name| OSC_PARAM_ORDER.contains(&name.as_str())))
        && call.args.first().is_none_or(|arg| {
            arg.name.is_some() || matches!(&arg.value, DslValue::Identifier { name, .. } if name.starts_with("oscKind."))
        })
}

fn compile_oscillator(
    call: &DslCall,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
) -> Result<AutomationValue, DslError> {
    // Mirrors upstream std_enums.js oscKind (sine..noise2d; noise/noise1d alias
    // kind 5, noise2d is the two-stage periodic noise). Compiles an `osc(...)`
    // value-position call into the automation value shape the runtime evaluator
    // consumes, mirroring upstream's parser transformOscInvocation plus the
    // validator's compileAutomationDescriptor: positional args fill
    // type/min/max/speed/offset/seed in order, kwargs select by name, every
    // field defaults as upstream defaults, min/max clamp into [0,1], nested
    // osc() fields are allowed, and the oscType resolves from an integer 0..6
    // or an oscKind name (bare or oscKind-qualified). Invalid programs throw
    // DslError, as everywhere else in this compiler.
    if depth > crate::automation::MAX_AUTOMATION_DEPTH {
        return Err(DslError::new(
            format!(
                "Automation nesting exceeds the maximum depth of {}",
                crate::automation::MAX_AUTOMATION_DEPTH
            ),
            &call.loc,
        ));
    }
    let mut fields: BTreeMap<&str, &DslValue> = BTreeMap::new();
    if call.arg_mode.as_deref() == Some("named") {
        for argument in &call.args {
            let Some(name) = &argument.name else {
                continue;
            };
            if !OSC_PARAM_ORDER.contains(&name.as_str()) {
                return Err(DslError::new(
                    format!(
                        "osc() unknown parameter '{name}'; valid: {}",
                        OSC_PARAM_ORDER.join(", ")
                    ),
                    &call.loc,
                ));
            }
            fields.insert(name.as_str(), &argument.value);
        }
    } else {
        for (argument, name) in call.args.iter().zip(OSC_PARAM_ORDER) {
            fields.insert(name, &argument.value);
        }
    }

    let raw_type = match fields.get("type") {
        Some(node) => random::child(node, scope, depth + 1, resolving, "k:type")?,
        None => Evaluated::Number(0.0),
    };
    let osc_type = match raw_type {
        Evaluated::Number(value) => {
            if !value.is_finite() || value.fract() != 0.0 || !(0.0..=6.0).contains(&value) {
                return Err(DslError::new(
                    "osc() type must resolve to a supported oscKind value (0-6)",
                    &call.loc,
                ));
            }
            value as i32
        }
        Evaluated::Identifier(raw) => {
            let kind_name = raw.strip_prefix("oscKind.").unwrap_or(&raw);
            match OSC_KIND_VALUES.iter().find(|(_, name)| *name == kind_name) {
                Some((kind, _)) => *kind,
                None => {
                    return Err(DslError::new(
                        format!(
                            "osc() type must resolve to a supported oscKind value; got {:?}",
                            raw
                        ),
                        &call.loc,
                    ));
                }
            }
        }
        Evaluated::String(raw) => {
            return Err(DslError::new(
                format!("String literal not allowed for osc() type: {raw:?}"),
                &call.loc,
            ));
        }
        _ => {
            return Err(DslError::new(
                "osc() type must resolve to a supported oscKind value",
                &call.loc,
            ));
        }
    };

    let number_field = |node: Option<&&DslValue>,
                        name: &str,
                        fallback: f64,
                        clamp: bool,
                        scope: &mut CompileScope|
     -> Result<AutomationField, DslError> {
        let Some(node) = node else {
            return Ok(AutomationField::Number(fallback));
        };
        let value = random::child(node, scope, depth + 1, resolving, &format!("k:{name}"))?;
        match value {
            Evaluated::Undefined => Ok(AutomationField::Number(fallback)),
            Evaluated::Automation(descriptor) => Ok(AutomationField::Ref(Box::new(descriptor))),
            Evaluated::Bool(true) => Ok(AutomationField::Number(1.0)),
            Evaluated::Bool(false) => Ok(AutomationField::Number(0.0)),
            Evaluated::Number(value) if value.is_finite() => {
                Ok(AutomationField::Number(if clamp {
                    value.clamp(0.0, 1.0)
                } else {
                    value
                }))
            }
            _ => Err(DslError::new(
                format!("osc() {name} must be a number or a nested osc()"),
                &call.loc,
            )),
        }
    };

    Ok(AutomationValue::Oscillator {
        osc_type,
        min: number_field(fields.get("min"), "min", 0.0, true, scope)?,
        max: number_field(fields.get("max"), "max", 1.0, true, scope)?,
        speed: number_field(fields.get("speed"), "speed", 1.0, false, scope)?,
        offset: number_field(fields.get("offset"), "offset", 0.0, false, scope)?,
        seed: number_field(fields.get("seed"), "seed", 1.0, false, scope)?,
    })
}

fn compile_automation_call(
    call: &DslCall,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
) -> Result<Evaluated, DslError> {
    if call.name != "osc" {
        // Offline inputs keep the default, but their random fields are
        // validated and drawn at the slots left free by keyword arguments.
        let (order, extra): (&[&str], &[&str]) = if call.name == "midi" {
            (
                &["channel", "mode", "min", "max", "sensitivity"],
                &["cc", "nrpn", "zone", "members"],
            )
        } else {
            (&["band", "min", "max"], &[])
        };
        let mut slots = order
            .iter()
            .copied()
            .filter(|name| !call.args.iter().any(|a| a.name.as_deref() == Some(*name)));
        for arg in draws::last_args(call) {
            let field = arg
                .name
                .as_deref()
                .or_else(|| slots.next())
                .ok_or_else(|| {
                    DslError::new(
                        format!("{}() has an excess positional argument", call.name),
                        &call.loc,
                    )
                })?;
            if (order.contains(&field) || extra.contains(&field))
                && draws::contains_random(&arg.value)
            {
                random::child(
                    &arg.value,
                    scope,
                    depth + 1,
                    resolving,
                    &format!("k:{field}"),
                )?;
            }
        }
        eprintln!(
            "Warning: {}() is unsupported in CPU ports; real-time input is unavailable. Ignoring this unsupported input value.",
            call.name
        );
        return Ok(Evaluated::Undefined);
    }
    compile_oscillator(call, scope, depth, resolving).map(Evaluated::Automation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::{CpuRenderer, RenderError, RenderOptions};

    fn definition_with_alias() -> EffectDefinition {
        EffectDefinition {
            namespace: "points".into(),
            func: "test".into(),
            kind: "filter".into(),
            domain: "image".into(),
            starter: None,
            params: BTreeMap::from([(
                "canonical".to_string(),
                ParameterSpec {
                    parameter_type: "int".into(),
                    default: serde_json::json!(5),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            )]),
            param_names: vec!["canonical".to_string()],
            textures: BTreeMap::new(),
            passes: vec![],
            iterated: false,
            external_texture: None,
            output_tex3d: None,
            output_geo: None,
            loop_role: None,
            draw_keys: BTreeMap::new(),
            param_aliases: Some(BTreeMap::from([(
                "alias".to_string(),
                "canonical".to_string(),
            )])),
            cooperating_groups: None,
            format: None,
            tiling: None,
            loop_level: None,
        }
    }

    fn loc() -> Location {
        Location {
            source_name: "test.dsl".into(),
            line: 1,
            column: 1,
            index: 0,
        }
    }

    fn named(name: &str, value: Evaluated) -> ResolvedArgument {
        ResolvedArgument {
            name: Some(name.to_string()),
            value,
            from_enum_identifier: false,
            loc: loc(),
        }
    }

    // audio()/midi() resolve their band/mode/channel/min/max keywords from the
    // argument list only. A let of the same spelling is therefore just a value:
    // it neither becomes a keyword slot nor keeps a positional argument from
    // taking one, and the call still yields the unsupported-input default.
    #[test]
    fn audio_midi_shadow_let_names_are_not_keywords() {
        let baseline =
            compile_dsl("search synth\nnoise(seed: 1).write(o0)", "keywords.dsl").unwrap();
        let RenderStep::Effect {
            params: baseline_params,
            ..
        } = &baseline.chains[0].steps[0]
        else {
            panic!("expected a baseline effect step")
        };
        for source in [
            "search synth\nlet band = 3\nnoise(scaleX: audio(band: band)).write(o0)",
            "search synth\nlet band = 3\nnoise(scaleX: audio(band)).write(o0)",
            "search synth\nlet low = 3\nlet high = 5\nnoise(scaleX: audio(band: low, min: high)).write(o0)",
            "search synth\nlet band = 3\nlet min = 0.2\nnoise(scaleX: audio(band, min)).write(o0)",
            "search synth\nlet mode = 2\nlet note = 60\nnoise(scaleX: midi(channel: 1, mode: mode, cc: note)).write(o0)",
            "search synth\nlet mode = 2\nnoise(scaleX: midi(1, mode)).write(o0)",
            "search synth\nlet channel = 1\nnoise(scaleX: midi(channel, 2)).write(o0)",
            // A let named like a keyword is still an ordinary value in a
            // positional slot; lets named low/high/note fill the slots their
            // positions select, never the keyword spellings.
            // A let does not consume a slot, so the full positional arity still
            // fits: three for audio(), five for midi().
            "search synth\nlet band = 3\nnoise(scaleX: audio(1, 2, 3)).write(o0)",
            "search synth\nlet mode = 2\nnoise(scaleX: midi(1, 2, 3, 4, 5)).write(o0)",
            "search synth\nlet band = 3\nnoise(scaleX: audio(0.1, band)).write(o0)",
            "search synth\nlet low = 3\nlet high = 5\nlet note = 60\nnoise(scaleX: midi(channel: 1, mode: 2, cc: note, min: low, max: high)).write(o0)",
        ] {
            let plan = compile_dsl(source, "keywords.dsl").unwrap();
            let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
                panic!("expected an effect step for {source}")
            };
            assert_eq!(params["scaleX"], baseline_params["scaleX"], "{source}");
            assert!(
                !matches!(params["scaleX"], ParamValue::Automation(_)),
                "{source} must not create live automation"
            );
        }
        // A same-named let does not occupy a keyword slot, so the arity check
        // still sees the surplus positional argument.
        for (source, call) in [
            (
                "search synth\nlet band = 3\nnoise(scaleX: audio(1, 2, 3, 4)).write(o0)",
                "audio",
            ),
            (
                "search synth\nlet mode = 2\nnoise(scaleX: midi(1, 2, 3, 4, 5, 6, 7)).write(o0)",
                "midi",
            ),
        ] {
            let error = compile_dsl(source, "keywords.dsl").unwrap_err();
            assert_eq!(
                error.message,
                format!("{call}() has an excess positional argument"),
                "{source}"
            );
        }
        // The keyword spellings are not reserved words for effect calls: a let
        // named audio still supplies a plain value.
        let plan = compile_dsl(
            "search synth\nlet audio = 4\nnoise(scaleX: audio).write(o0)",
            "keywords.dsl",
        )
        .unwrap();
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step")
        };
        assert_eq!(params["scaleX"], ParamValue::Float(4.0));
    }

    // _seed: takes a literal (compile-time arithmetic is folded), so any random
    // draw placed there, directly or inside a larger expression, is S013; an
    // out-of-range literal stays S012 and a literal seed still compiles.
    #[test]
    fn audio_midi_shadow_s013_random_part_seed() {
        const S013: &str = "S013: A random call cannot set _seed: it must be a literal";
        for source in [
            "search synth\nnoise(_seed: randInt(1, 5)).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: randInt(1, 5)).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: rand()).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: chance(0.5)).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: pick(1, 2)).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: randInt(1, 5) + 0).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: randInt(1, 5) * rand()).write(o0)",
            "search synth\npart p {\nnoise()\n}\npart q {\nuse(p, _seed: randInt(1, 5))\n}\nuse(q).write(o0)",
            "search synth\npart p {\nnoise(_seed: rand())\n}\nuse(p).write(o0)",
        ] {
            let error = compile_dsl(source, "seed.dsl").unwrap_err();
            assert_eq!(error.message, S013, "{source}");
        }
        for source in [
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: 3).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: 2 + 3).write(o0)",
        ] {
            compile_dsl(source, "seed.dsl").unwrap_or_else(|e| panic!("{source}: {e}"));
        }
        for source in [
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: 3.5).write(o0)",
            "search synth\npart p {\nnoise()\n}\nuse(p, _seed: 4294967296).write(o0)",
        ] {
            let error = compile_dsl(source, "seed.dsl").unwrap_err();
            assert!(error.message.starts_with("S012"), "{source}: {error}");
        }
    }

    #[test]
    fn alias_resolves_and_canonical_wins() {
        let definition = definition_with_alias();
        let bindings = BTreeMap::new();
        let mut diagnostics = Vec::new();
        let args = vec![named("alias", Evaluated::Number(10.0))];
        let normalized = normalize_arguments(
            "points/test",
            "test",
            &definition,
            &args,
            &bindings,
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(
            normalized.params.get("canonical"),
            Some(&ParamValue::Int(10))
        );

        // An explicitly supplied canonical name wins over the alias.
        let args = vec![
            named("canonical", Evaluated::Number(20.0)),
            named("alias", Evaluated::Number(10.0)),
        ];
        let normalized = normalize_arguments(
            "points/test",
            "test",
            &definition,
            &args,
            &bindings,
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(
            normalized.params.get("canonical"),
            Some(&ParamValue::Int(20))
        );
    }

    #[test]
    fn undefined_alias_skipped() {
        let definition = definition_with_alias();
        let bindings = BTreeMap::new();
        let mut diagnostics = Vec::new();
        let args = vec![named("alias", Evaluated::Undefined)];
        let normalized = normalize_arguments(
            "points/test",
            "test",
            &definition,
            &args,
            &bindings,
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        // An undefined alias value is skipped so the canonical parameter keeps
        // its declared default, as upstream's parameter loop does.
        assert_eq!(
            normalized.params.get("canonical"),
            Some(&ParamValue::Int(5))
        );
    }

    fn definition_with_numeric_defaults() -> EffectDefinition {
        let mut definition = definition_with_alias();
        definition.params = BTreeMap::from([
            (
                "steps".to_string(),
                ParameterSpec {
                    parameter_type: "int".into(),
                    default: serde_json::json!(4),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            ),
            (
                "gain".to_string(),
                ParameterSpec {
                    parameter_type: "float".into(),
                    default: serde_json::json!(0.5),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            ),
            (
                "offset".to_string(),
                ParameterSpec {
                    parameter_type: "vec3".into(),
                    default: serde_json::json!([1.0, 2.0, 3.0]),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            ),
            (
                "colorway".to_string(),
                ParameterSpec {
                    parameter_type: "palette".into(),
                    default: serde_json::json!(2),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            ),
            (
                "tint".to_string(),
                ParameterSpec {
                    parameter_type: "color".into(),
                    default: serde_json::json!("#ffffff"),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            ),
            (
                "channel".to_string(),
                ParameterSpec {
                    parameter_type: "member".into(),
                    default: serde_json::json!(0),
                    uniform: None,
                    define: None,
                    metadata: BTreeMap::new(),
                },
            ),
        ]);
        definition.param_names = vec![
            "steps".to_string(),
            "gain".to_string(),
            "offset".to_string(),
            "colorway".to_string(),
            "tint".to_string(),
            "channel".to_string(),
        ];
        definition
    }

    // Upstream reads a Boolean where an integer is expected as 1 or 0
    // (lang/validator.js: `node.type === 'Boolean' ? (node.value ? 1 : 0)`).
    #[test]
    fn boolean_integer_argument_reads_as_one_or_zero() {
        let mut definition = definition_with_numeric_defaults();
        definition
            .params
            .get_mut("steps")
            .unwrap()
            .metadata
            .insert("min".to_string(), serde_json::json!(0));
        for (flag, expected) in [(true, 1), (false, 0)] {
            let mut diagnostics = Vec::new();
            let args = vec![named("steps", Evaluated::Bool(flag))];
            let normalized = normalize_arguments(
                "test/numeric",
                "noise",
                &definition,
                &args,
                &BTreeMap::new(),
                &mut diagnostics,
                false,
                &loc(),
            )
            .unwrap();
            assert!(diagnostics.is_empty());
            assert_eq!(
                normalized.params.get("steps"),
                Some(&ParamValue::Int(expected))
            );
        }
    }

    // Upstream reports a numeric argument it clamped with S002 and keeps the
    // clamped value (lang/validator.js: `coerced.outOfRange`).
    #[test]
    fn clamped_integer_argument_reports_s002_with_both_values() {
        let mut definition = definition_with_numeric_defaults();
        definition
            .params
            .get_mut("steps")
            .unwrap()
            .metadata
            .insert("min".to_string(), serde_json::json!(1));
        definition
            .params
            .get_mut("steps")
            .unwrap()
            .metadata
            .insert("max".to_string(), serde_json::json!(8));
        let mut diagnostics = Vec::new();
        let args = vec![named("steps", Evaluated::Number(25.4))];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "S002");
        assert_eq!(diagnostics[0].severity, "warning");
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'steps' in noise() (got 25, clamped to 8)"
        );
        assert_eq!(normalized.params.get("steps"), Some(&ParamValue::Int(8)));
    }

    // Upstream reports an unusable integer argument as S016 and restores the
    // declared default (lang/validator.js: `pushDiag('S016', ...)` then
    // `value = def.default`).
    #[test]
    fn unusable_integer_argument_reports_s016_and_restores_the_default() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named("steps", Evaluated::Number(f64::INFINITY))];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "S016");
        assert_eq!(diagnostics[0].severity, "error");
        assert_eq!(
            diagnostics[0].message,
            "Integer parameter 'steps' in noise() requires a finite number (got Infinity)"
        );
        assert_eq!(normalized.params.get("steps"), Some(&ParamValue::Int(4)));
    }

    #[test]
    fn integer_outside_the_exact_range_reports_s016_and_restores_the_default() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named(
            "steps",
            Evaluated::Number(crate::param::DISCRETE_INT_LIMIT),
        )];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "S016");
        assert_eq!(
            diagnostics[0].message,
            "Integer parameter 'steps' in noise() must round to an exact integer within |value| < 16777216 (got 16777216)"
        );
        assert_eq!(normalized.params.get("steps"), Some(&ParamValue::Int(4)));
    }

    // Upstream's validator reports a non-finite argument as S002 and restores
    // the parameter's finite default instead of failing the program
    // (lang/validator.js: `!Number.isFinite(raw)` -> `value = def.default`).
    #[test]
    fn non_finite_float_argument_reports_s002_and_restores_the_default() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named("gain", Evaluated::Number(f64::INFINITY))];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "S002");
        assert_eq!(diagnostics[0].severity, "warning");
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'gain' in noise() (got Infinity, requires a finite number)"
        );
        assert_eq!(normalized.params.get("gain"), Some(&ParamValue::Float(0.5)));
    }

    #[test]
    fn non_finite_vector_component_reports_s002_and_restores_the_default() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named(
            "offset",
            Evaluated::Array(vec![
                Evaluated::Number(4.0),
                Evaluated::Number(f64::NAN),
                Evaluated::Number(6.0),
            ]),
        )];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "S002");
        assert_eq!(
            normalized.params.get("offset"),
            Some(&ParamValue::Vector(vec![1.0, 2.0, 3.0]))
        );
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'offset' in noise() (got NaN, requires a finite number)"
        );
    }

    // The source reports one warning per non-finite element and applies the
    // same rule to every numeric parameter whose type is not `int`.
    #[test]
    fn every_non_finite_component_reports_its_own_s002() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named(
            "offset",
            Evaluated::Array(vec![
                Evaluated::Number(f64::INFINITY),
                Evaluated::Number(2.0),
                Evaluated::Number(f64::NEG_INFINITY),
            ]),
        )];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(diagnostics[0].code, "S002");
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'offset' in noise() (got Infinity, requires a finite number)"
        );
        assert_eq!(
            diagnostics[1].message,
            "Argument out of range for 'offset' in noise() (got -Infinity, requires a finite number)"
        );
        assert_eq!(
            normalized.params.get("offset"),
            Some(&ParamValue::Vector(vec![1.0, 2.0, 3.0]))
        );
    }

    #[test]
    fn non_finite_palette_argument_reports_s002_and_restores_the_default() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named("colorway", Evaluated::Number(f64::NAN))];
        let normalized = normalize_arguments(
            "test/numeric",
            "noise",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'colorway' in noise() (got NaN, requires a finite number)"
        );
        assert_eq!(normalized.params.get("colorway"), Some(&ParamValue::Int(2)));
    }

    // A color default is written as a hex string in the catalog, so the
    // restore path decodes it the way a supplied hex string is decoded.
    #[test]
    fn non_finite_color_component_restores_a_hex_default() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named(
            "tint",
            Evaluated::Array(vec![
                Evaluated::Number(f64::INFINITY),
                Evaluated::Number(0.0),
                Evaluated::Number(0.0),
            ]),
        )];
        let normalized = normalize_arguments(
            "test/numeric",
            "text",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'tint' in text() (got Infinity, requires a finite number)"
        );
        assert_eq!(
            normalized.params.get("tint"),
            Some(&ParamValue::Vector(vec![1.0, 1.0, 1.0]))
        );
    }

    // A member parameter takes a number with no finite check in the source, so
    // the warning path never applies to it.
    #[test]
    fn non_finite_member_argument_takes_no_diagnostic_path() {
        let definition = definition_with_numeric_defaults();
        let mut diagnostics = Vec::new();
        let args = vec![named("channel", Evaluated::Number(f64::NAN))];
        let result = normalize_arguments(
            "test/numeric",
            "test",
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        );
        assert!(result.is_err());
        assert!(diagnostics.is_empty());
    }

    // --- vector components written with vecN(...) --------------------------

    fn sine_oscillator() -> AutomationValue {
        AutomationValue::Oscillator {
            osc_type: 0,
            min: AutomationField::Number(0.0),
            max: AutomationField::Number(1.0),
            speed: AutomationField::Number(1.0),
            offset: AutomationField::Number(0.0),
            seed: AutomationField::Number(1.0),
        }
    }

    fn definition_with_vector_params() -> EffectDefinition {
        let mut definition = definition_with_numeric_defaults();
        definition.params.insert(
            "rotation".to_string(),
            ParameterSpec {
                parameter_type: "vec3".into(),
                default: serde_json::json!([0.0, 0.0, 0.0]),
                uniform: Some("rotation".into()),
                define: None,
                metadata: BTreeMap::from([
                    ("min".to_string(), serde_json::json!(-180)),
                    ("max".to_string(), serde_json::json!(180)),
                ]),
            },
        );
        definition.params.insert(
            "imageSize".to_string(),
            ParameterSpec {
                parameter_type: "vec2".into(),
                default: serde_json::json!([1024.0, 1024.0]),
                uniform: Some("imageSize".into()),
                define: None,
                metadata: BTreeMap::new(),
            },
        );
        definition.params.insert(
            "bounds".to_string(),
            ParameterSpec {
                parameter_type: "vec4".into(),
                default: serde_json::json!([0.0, 0.0, 1.0, 1.0]),
                uniform: Some("bounds".into()),
                define: None,
                metadata: BTreeMap::new(),
            },
        );
        definition
    }

    fn vector(width: usize, values: Vec<Evaluated>) -> Evaluated {
        Evaluated::Vector { width, values }
    }

    fn normalize_vector_argument(
        name: &str,
        call: &str,
        value: Evaluated,
    ) -> (BTreeMap<String, ParamValue>, Vec<DslDiagnostic>) {
        let definition = definition_with_vector_params();
        let mut diagnostics = Vec::new();
        let args = vec![named(name, value)];
        let normalized = normalize_arguments(
            "test/vector",
            call,
            &definition,
            &args,
            &BTreeMap::new(),
            &mut diagnostics,
            false,
            &loc(),
        )
        .expect("a vector component is a diagnostic, not a compile failure");
        (normalized.params, diagnostics)
    }

    // Upstream's vec3 parameter branch keeps an `osc(...)` binding as a vector
    // component (lang/validator.js vec3 branch:
    // `compileAutomationDescriptor(arg)`) and its runtime resolves each bound
    // component inside the parameter's declared range
    // (src/runtime/automation.js resolveAutomationUniform).
    #[test]
    fn vec3_parameter_keeps_an_oscillator_component_and_resolves_it_per_time() {
        let (params, diagnostics) = normalize_vector_argument(
            "rotation",
            "meshRender",
            vector(
                3,
                vec![
                    Evaluated::Automation(sine_oscillator()),
                    Evaluated::Number(10.0),
                    Evaluated::Number(20.0),
                ],
            ),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            params.get("rotation"),
            Some(&ParamValue::BoundVector(vec![
                VectorComponent::Automation(sine_oscillator()),
                VectorComponent::Number(10.0),
                VectorComponent::Number(20.0),
            ]))
        );
        let definition = definition_with_vector_params();
        for (time, expected) in [(0.0_f32, -180.0_f32), (0.25, 0.0), (0.5, 180.0)] {
            let resolved = crate::param::resolve_effect_automation(&definition, &params, time);
            let Some(ParamValue::Vector(values)) = resolved.get("rotation") else {
                panic!(
                    "expected a resolved vector, got {:?}",
                    resolved.get("rotation")
                );
            };
            assert!(
                (values[0] - expected).abs() < 1e-4,
                "time {time}: {values:?}"
            );
            assert_eq!(values[1], 10.0);
            assert_eq!(values[2], 20.0);
        }
    }

    // The pinned authority accepts a binding only in its vec3 branch: a vec2 or
    // vec4 constructor component that is not a number takes 0 with S002
    // (lang/validator.js vec2/vec4 branches: `value.push(0)`).
    #[test]
    fn vec2_and_vec4_constructors_substitute_zero_for_a_binding() {
        for (name, call, width, rest, expected) in [
            (
                "imageSize",
                "media",
                2,
                vec![Evaluated::Number(1024.0)],
                vec![0.0, 1024.0],
            ),
            (
                "bounds",
                "remap",
                4,
                vec![
                    Evaluated::Number(0.0),
                    Evaluated::Number(1.0),
                    Evaluated::Number(1.0),
                ],
                vec![0.0, 0.0, 1.0, 1.0],
            ),
        ] {
            let mut values = vec![Evaluated::Automation(sine_oscillator())];
            values.extend(rest);
            let (params, diagnostics) =
                normalize_vector_argument(name, call, vector(width, values));
            assert_eq!(diagnostics.len(), 1, "{name}");
            assert_eq!(diagnostics[0].code, "S002");
            assert_eq!(diagnostics[0].severity, "warning");
            assert_eq!(
                diagnostics[0].message,
                format!("Argument out of range for '{name}' in {call}()")
            );
            assert_eq!(params.get(name), Some(&ParamValue::Vector(expected)));
            let definition = definition_with_vector_params();
            for time in [0.0_f32, 0.25, 0.5] {
                let resolved = crate::param::resolve_effect_automation(&definition, &params, time);
                assert_eq!(resolved.get(name), params.get(name), "{name} at {time}");
            }
        }
    }

    // A color parameter takes either constructor width, and each component that
    // is not a number takes 0 with S002 (lang/validator.js color branch).
    #[test]
    fn color_constructor_substitutes_zero_for_a_binding() {
        let (params, diagnostics) = normalize_vector_argument(
            "tint",
            "text",
            vector(
                3,
                vec![
                    Evaluated::Automation(sine_oscillator()),
                    Evaluated::Number(0.25),
                    Evaluated::Number(0.5),
                ],
            ),
        );
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "S002");
        assert_eq!(
            diagnostics[0].message,
            "Argument out of range for 'tint' in text()"
        );
        assert_eq!(
            params.get("tint"),
            Some(&ParamValue::Vector(vec![0.0, 0.25, 0.5]))
        );
    }

    // An array literal substitutes 0 for an element that is not a number with
    // its own S002 message (lang/validator.js array-literal branch).
    #[test]
    fn array_literal_substitutes_zero_for_a_binding() {
        for (name, call, expected) in [
            ("tint", "text", vec![0.0, 0.25, 0.5]),
            ("rotation", "meshRender", vec![0.0, 10.0, 20.0]),
        ] {
            let (params, diagnostics) = normalize_vector_argument(
                name,
                call,
                Evaluated::Array(vec![
                    Evaluated::Automation(sine_oscillator()),
                    Evaluated::Number(expected[1] as f64),
                    Evaluated::Number(expected[2] as f64),
                ]),
            );
            assert_eq!(diagnostics.len(), 1, "{name}");
            assert_eq!(diagnostics[0].code, "S002");
            assert_eq!(
                diagnostics[0].message,
                format!("Array element must be a number for '{name}' in {call}()")
            );
            assert_eq!(params.get(name), Some(&ParamValue::Vector(expected)));
        }
    }

    // --- non-finite elements of an inline array literal --------------------

    // The same array-literal path runs against the shipped catalog: a non-finite
    // element of a mat3 basis or a color literal is S002 naming the value, and
    // the parameter keeps its declared finite default (the identity basis for
    // renderCubemap3d's cubeBasis, the neutral gray for solid's color).
    fn compile_inline_array(body: &str, search: &str) -> RenderPlan {
        compile_dsl(
            &format!("search {search}\n{body}\nrender(o0)"),
            "nonfinite_inline_array.dsl",
        )
        .expect("a non-finite inline array element is a diagnostic, not a failure")
    }

    fn effect_param(plan: &RenderPlan, effect_id: &str, name: &str) -> ParamValue {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .find_map(|step| match step {
                RenderStep::Effect {
                    effect_id: id,
                    params,
                    ..
                } if id == effect_id => Some(params[name].clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected a {effect_id} step"))
    }

    fn assert_inline_array_s002(plan: &RenderPlan, name: &str, call: &str, got: &str) {
        assert_eq!(plan.diagnostics.len(), 1, "{:?}", plan.diagnostics);
        let diagnostic = &plan.diagnostics[0];
        assert_eq!(diagnostic.code, "S002");
        assert_eq!(diagnostic.severity, "warning");
        assert_eq!(
            diagnostic.message,
            format!(
                "Argument out of range for '{name}' in {call}() (got {got}, requires a finite number)"
            )
        );
        assert_eq!(diagnostic.loc.line, 2, "{:?}", diagnostic.loc);
    }

    // NaN, Infinity and -Infinity each name their own value, at the first
    // position and at the last one, which a first-position-only check misses.
    #[test]
    fn non_finite_cube_basis_element_reports_s002_and_restores_the_identity() {
        let identity = vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        for (element, got) in [
            ("0 / 0", "NaN"),
            ("1 / 0", "Infinity"),
            ("-1 / 0", "-Infinity"),
        ] {
            for basis in [
                format!("{element}, 0, 0, 0, 1, 0, 0, 0, 1"),
                format!("1, 0, 0, 0, 1, 0, 0, 0, {element}"),
            ] {
                let plan = compile_inline_array(
                    &format!(
                        "noise3d(volumeSize:4).renderCubemap3d(cubeBasis: [{basis}]).write(o0)"
                    ),
                    "synth3d, render",
                );
                assert_inline_array_s002(&plan, "cubeBasis", "renderCubemap3d", got);
                assert_eq!(
                    effect_param(&plan, "render/renderCubemap3d", "cubeBasis"),
                    ParamValue::Vector(identity.clone()),
                    "{basis}"
                );
            }
        }
    }

    #[test]
    fn non_finite_solid_color_element_reports_s002_and_restores_the_neutral() {
        for (element, got) in [
            ("0 / 0", "NaN"),
            ("1 / 0", "Infinity"),
            ("-1 / 0", "-Infinity"),
        ] {
            let plan = compile_inline_array(
                &format!("solid(color: [{element}, 0.2, 0.3]).write(o0)"),
                "synth",
            );
            assert_inline_array_s002(&plan, "color", "solid", got);
            assert_eq!(
                effect_param(&plan, "synth/solid", "color"),
                ParamValue::Vector(vec![0.5, 0.5, 0.5]),
                "{element}"
            );
        }
    }

    // A finite inline array literal is untouched and draws no diagnostic, so
    // the restore path above cannot be confused with a dropped value.
    #[test]
    fn finite_inline_arrays_keep_every_supplied_element() {
        for (basis, expected) in [
            (
                "1, 0, 0, 0, 1, 0, 0, 0, 1",
                vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            ),
            (
                "2, 0, 0, 0, 1, 0, 0, 0, 0.5",
                vec![2.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.5],
            ),
        ] {
            let plan = compile_inline_array(
                &format!("noise3d(volumeSize:4).renderCubemap3d(cubeBasis: [{basis}]).write(o0)"),
                "synth3d, render",
            );
            assert!(
                plan.diagnostics.is_empty(),
                "{basis}: {:?}",
                plan.diagnostics
            );
            assert_eq!(
                effect_param(&plan, "render/renderCubemap3d", "cubeBasis"),
                ParamValue::Vector(expected),
                "{basis}"
            );
        }
        let plan = compile_inline_array("solid(color: [0.1, 0.2, 0.3]).write(o0)", "synth");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(
            effect_param(&plan, "synth/solid", "color"),
            ParamValue::Vector(vec![0.1, 0.2, 0.3])
        );
    }

    // A bare-alias copy back to the name being declared re-enters that name's
    // first declaration, so `let a = noise` then `let noise = a` is a cycle at
    // the closing `let`, whether or not a later call reads it. `search synth,
    // mixer` and `seed 7` are lines 1 and 2, so the closing `let` is line 4.
    fn compile_bare_alias(body: &str) -> Result<RenderPlan, DslError> {
        compile_dsl(
            &format!("search synth, mixer\nseed 7\n{body}\nrender(o0)\n"),
            "bare_alias_cycle.dsl",
        )
    }

    fn assert_bare_alias_cycle(body: &str) {
        let error = compile_bare_alias(body).err().unwrap_or_else(|| {
            panic!("a bare-alias copy back to its own name must be refused: {body:?}")
        });
        assert_eq!(
            error.message, "S001: Automation cycle detected: noise -> a -> noise",
            "unexpected diagnostic for {body:?}"
        );
        assert_eq!(
            error.line, 4,
            "the cycle must be blamed on the closing let, not the call: {body:?}"
        );
    }

    #[test]
    fn bare_alias_cycle_fires_on_the_closing_declaration() {
        assert_bare_alias_cycle("let a = noise\nlet noise = a\nnoise().write(o0)\n");
    }

    #[test]
    fn bare_alias_cycle_fires_without_a_later_call() {
        assert_bare_alias_cycle("let a = noise\nlet noise = a\n");
    }

    #[test]
    fn repeated_calls_do_not_move_bare_alias_blame_to_the_call_site() {
        assert_bare_alias_cycle(
            "let a = noise\nlet noise = a\nnoise().write(o0)\nnoise().write(o1)\n",
        );
    }

    #[test]
    fn bare_alias_rebound_through_distinct_names_still_draws() {
        let plan = compile_bare_alias("let b = noise\nlet c = b\nlet b = c\nb().write(o0)\n")
            .unwrap_or_else(|error| panic!("distinct-name rebinding: {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "distinct-name rebinding: got {:?}",
            plan.diagnostics
        );
        let steps = &plan.chains.last().expect("statement chain").steps;
        assert_eq!(steps.len(), 2, "expected effect and write steps");
        let RenderStep::Effect {
            effect_id, params, ..
        } = &steps[0]
        else {
            panic!("distinct-name rebinding: expected an effect step");
        };
        assert_eq!(
            effect_id, "synth/noise",
            "distinct-name rebinding effect id"
        );
        assert!(
            matches!(params.get("seed"), Some(ParamValue::Int(_))),
            "distinct-name rebinding: got seed {:?}",
            params.get("seed")
        );
    }

    #[test]
    fn bare_alias_first_declaration_still_draws() {
        let plan = compile_bare_alias("let a = noise\na().write(o0)\n")
            .unwrap_or_else(|error| panic!("first declaration: {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "first declaration: got {:?}",
            plan.diagnostics
        );
        let RenderStep::Effect { effect_id, .. } =
            &plan.chains.last().expect("statement chain").steps[0]
        else {
            panic!("first declaration: expected an effect step");
        };
        assert_eq!(effect_id, "synth/noise", "first declaration effect id");
    }

    // --- GAP-838: a `let` that re-enters its own expansion is refused ---------
    //
    // A chain argument that is still open cannot be its own argument: the
    // compiler returns a diagnostic instead of recursing. Every case below runs
    // through a plain `compile_dsl`, so a regression aborts the test process with
    // a stack overflow rather than passing quietly. Removing the `open_chains`
    // check in `CompileScope::compile_inline_chain` makes the two `Circular
    // effect binding` cases (and the alias copy below) overflow the stack.
    fn compile_gap_838(body: &str) -> Result<RenderPlan, DslError> {
        compile_dsl(
            &format!("search synth, mixer\nseed 7\n{body}\n"),
            "gap_838.dsl",
        )
    }

    fn gap_838_cycle(body: &str, name: &str) {
        let error = compile_gap_838(body).expect_err("a let cycle must be refused");
        assert_eq!(
            error.message,
            format!("Circular effect binding '{name}'"),
            "{body:?}"
        );
        assert_eq!((error.line, error.column), (3, 29), "{body:?}");
    }

    // (1) `c`'s saved argument reads `c`, so the declaration is its own input.
    #[test]
    fn gap_838_self_cycle_is_a_diagnostic() {
        gap_838_cycle(
            "let c = blendMode(blendTex: noise().c());\nnoise().c().write(o0)",
            "c",
        );
    }

    // (2) Two saved mixers reach each other; the loop closes when `a` reopens.
    #[test]
    fn gap_838_mutual_cycle_is_a_diagnostic() {
        gap_838_cycle(
            "let a = blendMode(blendTex: noise().b());\n\
             let b = blendMode(blendTex: noise().a());\n\
             noise().a().write(o0)",
            "a",
        );
    }

    // A bare alias copied back into its own argument really recurses: `c` names
    // `a`, whose argument reads `c`. With the guard removed this program
    // overflows the stack, so the diagnostic below is load-bearing.
    #[test]
    fn gap_838_alias_copied_into_its_own_argument_is_a_diagnostic() {
        gap_838_cycle(
            "let a = blendMode(blendTex: noise().c());\nlet c = a;\n\
             noise().a().write(o0)",
            "c",
        );
    }

    // (3) The redeclared bare alias `let a = noise().noise()` never reaches a
    // cycle: a two-call chain is not callable, so `a()` is refused while the
    // callee resolves, before any expansion opens. The contract is a plain
    // compilation error at the same line and column as the cycle cases -- not a
    // stack overflow. The neighbouring program renames the two-call chain and
    // has no reuse at all, yet is refused identically, so this assertion tracks
    // the non-callable rule rather than cycle detection.
    #[test]
    fn gap_838_redeclared_bare_alias_cycle_is_refused_before_expanding() {
        let expected = "Unknown effect \"a\" in search namespaces synth, mixer";
        let cycle = compile_gap_838(
            "let a = noise().noise();\nlet c = a();\n\
             let a = blendMode(blendTex: c);\nnoise().a().write(o0)",
        )
        .expect_err("a redeclared bare-alias chain must be refused");
        assert_eq!(cycle.message, expected);
        assert_eq!((cycle.line, cycle.column), (5, 29));
        let no_cycle = compile_gap_838(
            "let b = noise().noise();\nlet c = b();\n\
             let a = blendMode(blendTex: c);\nnoise().a().write(o0)",
        )
        .expect_err("a two-call chain is not callable");
        assert_eq!(no_cycle.message, expected.replace("\"a\"", "\"b\""));
        assert_eq!((no_cycle.line, no_cycle.column), (5, 29));
    }

    // Non-vacuity: the guard refuses only a reopened argument. An unused
    // binding, an earlier same-named binding, a single use of a saved mixer, a
    // bare alias of a one-call binding and one half of a mutual pair all
    // compile with no diagnostics, so the assertions above are not satisfied by
    // a compiler that rejects every `let`.
    #[test]
    fn gap_838_control_programs_still_compile() {
        for body in [
            "let c = blendMode(blendTex: noise());\nnoise().write(o0)",
            "let c = blendMode(blendTex: noise());\n\
             let c = blendMode(blendTex: noise().c());\nnoise().c().write(o0)",
            "let c = blendMode(blendTex: noise());\nnoise().c().write(o0)",
            "let a = blendMode(blendTex: noise());\nlet c = a;\nnoise().a().write(o0)",
            "let a = blendMode(blendTex: noise().b());\n\
             let b = blendMode(blendTex: noise());\nnoise().a().write(o0)",
        ] {
            let plan = compile_gap_838(&format!("{body}\nrender(o0)"))
                .unwrap_or_else(|error| panic!("control must compile: {body:?}: {error}"));
            assert!(
                plan.diagnostics.is_empty(),
                "{body:?}: {:?}",
                plan.diagnostics
            );
            assert!(!plan.chains.is_empty(), "{body:?}");
        }
    }

    // Two-pixel renders keep the expected colours readable.
    fn render_options() -> RenderOptions {
        RenderOptions {
            width: 2,
            height: 1,
            seed: 3,
            ..RenderOptions::default()
        }
    }

    // A `let`-bound chain names a hidden surface, so `write(tex)` never lands on
    // o0..o7. With the current binding rule every reference to the binding
    // expands its own hidden surface, so the write target and a later
    // `read(tex)` do not alias each other either.
    #[test]
    fn named_surface_isolation_write_and_read_stay_off_the_output_surfaces() {
        let source = "search synth\nlet tex = solid(color: #ff0000)\n\
                      solid(color: #00ff00).write(tex)\nread(tex).write(o0)\nrender(o0)\n";
        let plan = compile_dsl(source, "<test>").expect("named surface program compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(
            write_surfaces(&plan),
            ["inline:0".to_string(), "o0".to_string()],
            "only the explicit o0 write may reach an output surface"
        );
        let shapes: Vec<String> = step_shape(&plan).into_iter().flatten().collect();
        assert!(
            shapes
                .iter()
                .all(|step| !step.starts_with("write:o") || step == "write:o0"),
            "a named write reached an output surface: {shapes:?}"
        );
        assert!(
            shapes.iter().any(|step| step == "read:inline:1"),
            "read(tex) must name a hidden surface, got {shapes:?}"
        );
        let mut renderer = CpuRenderer::new().expect("renderer");
        let err = renderer
            .render(source, &render_options())
            .expect_err("the write and read expand to different hidden surfaces");
        assert!(
            matches!(err, RenderError::UnwrittenSurface { ref surface } if surface == "inline:1"),
            "unexpected error: {err}"
        );
    }

    // Two differently named surfaces keep separate storage: a hidden chain
    // surface and an alias of o3 receive their own writes, and neither one
    // disturbs the other's channel.
    #[test]
    fn named_surface_isolation_distinct_names_do_not_alias() {
        let source = "search synth\nlet a = solid(color: #ff0000)\nlet b = o3\n\
                      solid(color: #00ff00).write(a)\nsolid(color: #ffff00).write(b)\n\
                      solid(color: #0000ff).write(o0)\nread(o0).write(o1)\nrender(o1)\n";
        let plan = compile_dsl(source, "<test>").expect("named surfaces compile");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(
            write_surfaces(&plan),
            [
                "inline:0".to_string(),
                "o3".to_string(),
                "o0".to_string(),
                "o1".to_string()
            ],
            "each named write must keep its own target"
        );
        assert_eq!(
            channel_pixels(source)[0..4],
            [0, 0, 255, 255],
            "render(o1) must follow o0"
        );

        // The alias reaches exactly o3, so rendering o3 sees the yellow write.
        let aliased = "search synth\nlet b = o3\nsolid(color: #ffff00).write(b)\nrender(o3)\n";
        assert_eq!(channel_pixels(aliased)[0..4], [255, 255, 0, 255]);

        // A hidden write of the same shape cannot fill o2 instead.
        let mut renderer = CpuRenderer::new().expect("renderer");
        let err = renderer
            .render(
                "search synth\nlet a = solid(color: #ff0000)\nsolid(color: #00ff00).write(a)\nrender(o2)\n",
                &render_options(),
            )
            .expect_err("the hidden write cannot fill o2");
        assert!(
            matches!(err, RenderError::UnwrittenSurface { ref surface } if surface == "o2"),
            "unexpected error: {err}"
        );
    }

    // Interleaving writes to hidden named surfaces between writes to all eight
    // output channels leaves each channel holding exactly its own colour, so no
    // named surface shared storage with o0..o7.
    #[test]
    fn named_surface_isolation_writes_leave_all_output_channels_intact() {
        const EXPECTED: [[u8; 4]; 8] = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            [255, 255, 0, 255],
            [0, 255, 255, 255],
            [255, 0, 255, 255],
        ];
        let base = multi_output_base();
        let source = format!(
            "{base}let tex = solid(color: #808080)\n\
             solid(color: #000000).write(tex)\n\
             let buf = solid(color: #808080)\n\
             solid(color: #808080).write(buf)\n"
        );
        let plan = compile_dsl(&source, "<test>").expect("interleaved named writes compile");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert!(
            plan.chains
                .iter()
                .flat_map(|chain| chain.steps.iter())
                .filter_map(|step| match step {
                    RenderStep::Write { surface, .. } => Some(surface.clone()),
                    _ => None,
                })
                .eq((0..8)
                    .map(|index| format!("o{index}"))
                    .chain(["inline:0".to_string(), "inline:1".to_string()])),
            "named writes must target hidden surfaces only"
        );
        for (index, expected) in EXPECTED.iter().enumerate() {
            let read_back = format!("{source}read(o{index}).write(o0)\nrender(o0)\n");
            for (slot, pixel) in channel_pixels(&read_back).chunks_exact(4).enumerate() {
                assert_eq!(
                    pixel, expected,
                    "o{index} pixel {slot} was clobbered by a named write"
                );
            }
        }
    }

    // The eight output surfaces a program can write are independent channels:
    // writing o0..o7 in one program keeps one stored surface per name, and each
    // channel reads back exactly what that channel's own chain wrote.
    fn multi_output_base() -> String {
        const COLORS: [&str; 8] = [
            "#ff0000", "#00ff00", "#0000ff", "#ffffff", "#000000", "#ffff00", "#00ffff", "#ff00ff",
        ];
        let mut source = String::from("search synth\n");
        for (index, color) in COLORS.iter().enumerate() {
            source.push_str(&format!("solid(color: {color}).write(o{index})\n"));
        }
        source
    }

    fn channel_pixels(source: &str) -> Vec<u8> {
        let options = crate::renderer::RenderOptions {
            width: 2,
            height: 1,
            seed: 3,
            ..crate::renderer::RenderOptions::default()
        };
        let mut renderer = crate::renderer::CpuRenderer::new().expect("renderer");
        renderer
            .render(source, &options)
            .unwrap_or_else(|error| panic!("render failed: {error:?}"))
            .surface
            .to_rgba8()
    }

    fn write_surfaces(plan: &RenderPlan) -> Vec<String> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Write { surface, .. } => Some(surface.clone()),
                _ => None,
            })
            .collect()
    }

    fn read_surfaces(plan: &RenderPlan) -> Vec<String> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Read { surface, .. } => Some(surface.clone()),
                _ => None,
            })
            .collect()
    }

    fn step_shape(plan: &RenderPlan) -> Vec<Vec<String>> {
        plan.chains
            .iter()
            .map(|chain| {
                chain
                    .steps
                    .iter()
                    .map(|step| match step {
                        RenderStep::Effect { effect_id, .. } => format!("effect:{effect_id}"),
                        RenderStep::Write { surface, .. } => format!("write:{surface}"),
                        RenderStep::Read { surface, .. } => format!("read:{surface}"),
                        other => format!("{other:?}"),
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn multi_output_writes_to_o0_through_o7_stay_isolated() {
        const EXPECTED: [[u8; 4]; 8] = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            [255, 255, 0, 255],
            [0, 255, 255, 255],
            [255, 0, 255, 255],
        ];
        let base = multi_output_base();
        // Every channel paints a distinct colour, so a swapped or shared
        // surface cannot pass by accident.
        for (left, left_pixel) in EXPECTED.iter().enumerate() {
            for right_pixel in &EXPECTED[left + 1..] {
                assert_ne!(left_pixel, right_pixel, "channels are not distinct");
            }
        }
        let source = format!("{base}read(o7).write(o0)\nrender(o0)\n");
        let plan = compile_dsl(&source, "multi-output").expect("multi-output program compiles");
        assert!(
            plan.diagnostics.is_empty(),
            "unexpected diagnostics {:?}",
            plan.diagnostics
        );
        let mut expected_writes: Vec<String> = (0..8).map(|index| format!("o{index}")).collect();
        expected_writes.push("o0".into());
        assert_eq!(
            write_surfaces(&plan),
            expected_writes,
            "each write must name its own surface"
        );
        assert_eq!(
            read_surfaces(&plan),
            ["o7".to_string()],
            "the cross-channel read must read the neighbouring surface"
        );

        // Reading a channel back into o0 renders exactly that channel's pixels,
        // so a clobber by any neighbouring write shows up as another colour.
        for (index, expected) in EXPECTED.iter().enumerate() {
            let read_back = format!("{base}read(o{index}).write(o0)\nrender(o0)\n");
            let pixels = channel_pixels(&read_back);
            assert_eq!(pixels.len(), 2 * 4, "o{index}: unexpected pixel count");
            for (slot, pixel) in pixels.chunks_exact(4).enumerate() {
                assert_eq!(
                    pixel, expected,
                    "o{index} pixel {slot} is {pixel:?}, expected {expected:?}"
                );
                assert_ne!(
                    pixel,
                    EXPECTED[(index + 1) % 8],
                    "o{index} holds the neighbouring channel's value"
                );
            }
        }

        // The rendered surface follows the last write to o0, not the first.
        let rendered = channel_pixels(&source);
        for pixel in rendered.chunks_exact(4) {
            assert_eq!(pixel, EXPECTED[7], "render(o0) is {pixel:?}, expected o7");
        }
    }

    // A feedback chain that reads o0 must see o0's own stored surface only: the
    // write that precedes it, never a neighbouring channel's output or a hidden
    // intermediate surface. The plan keeps one pass per effect and one write per
    // surface name, and rendering the feedback chain with an unrelated channel
    // written beside it must not change a single pixel.
    #[test]
    fn feedback_surface_isolation_keeps_self_reads_and_neighbour_channels_apart() {
        const RED: &str = "solid(color: #ff0000)";
        let self_read = format!(
            "search synth, filter\n{RED}.write(o0)\n\
             read(o0).feedback(_id: \"fb\", iterationCount: 2).write(o0)\nrender(o0)\n"
        );
        let neighbour = format!(
            "search synth, filter\n{RED}.write(o0)\nsolid(color: #00ff00).write(o1)\n\
             read(o0).feedback(_id: \"fb\", iterationCount: 2).write(o0)\nrender(o0)\n"
        );
        let neighbour_o1 = neighbour.replace("render(o0)\n", "render(o1)\n");
        let plan = compile_dsl(&self_read, "self-read").expect("self read compiles");
        let plan_with_neighbour = compile_dsl(&neighbour, "neighbour").expect("neighbour compiles");
        for (label, compiled) in [("self-read", &plan), ("neighbour", &plan_with_neighbour)] {
            assert!(
                compiled.diagnostics.is_empty(),
                "{label}: {:?}",
                compiled.diagnostics
            );
            assert_eq!(
                read_surfaces(compiled),
                ["o0".to_string()],
                "{label}: the feedback chain must read its own channel"
            );
            assert_eq!(
                feedback_keys(compiled),
                [(
                    "filter/feedback".to_string(),
                    Some("fb".to_string()),
                    Some("id_fb@filter.feedback".to_string()),
                    None
                )],
                "{label}: the feedback pass must keep its element state key"
            );
        }
        assert_eq!(
            write_surfaces(&plan),
            ["o0".to_string(), "o0".to_string()],
            "the self read must rewrite o0 only"
        );
        assert_eq!(
            write_surfaces(&plan_with_neighbour),
            ["o0".to_string(), "o1".to_string(), "o0".to_string()],
            "the neighbouring channel must keep its own surface"
        );
        // The unrelated o1 write lands between the two o0 writes in its own
        // chain; the feedback chain still reads o0.
        assert_eq!(
            step_shape(&plan_with_neighbour),
            vec![
                vec!["effect:synth/solid".to_string(), "write:o0".to_string()],
                vec!["effect:synth/solid".to_string(), "write:o1".to_string()],
                vec![
                    "read:o0".to_string(),
                    "effect:filter/feedback".to_string(),
                    "write:o0".to_string()
                ],
            ]
        );

        let self_pixels = channel_pixels(&self_read);
        assert_eq!(
            channel_pixels(&neighbour),
            self_pixels,
            "writing o1 clobbered the o0 feedback chain"
        );
        let o1_pixels = channel_pixels(&neighbour_o1);
        assert_ne!(
            o1_pixels, self_pixels,
            "the neighbouring channel is not distinct, so isolation is untested"
        );

        // Reading o1 into o0 reads the neighbour, proving the two stored
        // surfaces differ and the feedback read above was o0's own value.
        let from_o1 = format!(
            "search synth, filter\n{RED}.write(o0)\nsolid(color: #00ff00).write(o1)\n\
             read(o1).write(o0)\nrender(o0)\n"
        );
        assert_eq!(
            channel_pixels(&from_o1),
            o1_pixels,
            "read(o1) did not return o1's stored surface"
        );
        assert_ne!(
            channel_pixels(&from_o1),
            self_pixels,
            "read(o1) returned o0's surface"
        );

        // Intermediate surfaces have no user-visible names in 2.x: a named
        // write/read is refused, so it cannot shadow o0..o7. A chain argument's
        // hidden surface is still separate from every output channel.
        for named in ["write(a)", "read(a)"] {
            let source = format!("search synth, filter\n{RED}.{named}\nrender(o0)\n");
            assert!(
                compile_dsl(&source, "named-surface").is_err(),
                "{named} must not name an intermediate surface"
            );
        }
        let inline = format!(
            "search synth, mixer\n{RED}.write(o0)\n\
             solid(color: #00ff00).blendMode(blendTex: read(o0)).write(o1)\n\
             render(o0)\n"
        );
        let inline_plan = compile_dsl(&inline, "inline").expect("inline argument compiles");
        assert!(
            inline_plan.diagnostics.is_empty(),
            "{:?}",
            inline_plan.diagnostics
        );
        assert_eq!(
            write_surfaces(&inline_plan),
            ["o0".to_string(), "o1".to_string()],
            "the inline argument must not add an output write"
        );
        assert_eq!(
            read_surfaces(&inline_plan),
            Vec::<String>::new(),
            "the inline argument must not read an output channel"
        );
        assert_eq!(
            channel_pixels(&inline),
            self_pixels,
            "the hidden inline surface clobbered o0"
        );
    }

    // (effect_id, element_id, state_key, media_texture_id) per effect step.
    type FeedbackKey = (String, Option<String>, Option<String>, Option<String>);

    fn feedback_keys(plan: &RenderPlan) -> Vec<FeedbackKey> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Effect {
                    effect_id,
                    element_id,
                    state_key,
                    media_texture_id,
                    ..
                } => Some((
                    effect_id.clone(),
                    element_id.clone(),
                    state_key.clone(),
                    media_texture_id.clone(),
                )),
                _ => None,
            })
            .filter(|(effect_id, ..)| effect_id == "filter/feedback")
            .collect()
    }

    // A `let` that is never used still holds an earlier value; compiling it must
    // not rebind or shift the live chain's own output surfaces.
    #[test]
    fn unused_saved_chain_with_an_earlier_value_keeps_live_output_bindings() {
        const LIVE: &str =
            "noise(seed: 5).write(o0)\nsolid(color: #00ff00).write(o1)\nrender(o1)\n";
        let control = format!("search synth, filter\nseed 7\n{LIVE}");
        let with_unused = format!(
            "search synth, filter\nseed 7\nlet saved = noise(seed: 64)\n\
             let chain = noise(seed: 64).blur()\nlet k = 4\n{LIVE}"
        );

        let control_plan = compile_dsl(&control, "control").expect("control compiles");
        let unused_plan = compile_dsl(&with_unused, "unused").expect("unused let compiles");
        // The unused saves must be recorded as declarations, not dropped from
        // the AST, so the test would notice a parse-level loss too.
        assert_eq!(
            unused_plan
                .ast
                .bindings
                .iter()
                .map(|binding| binding.name.as_str())
                .collect::<Vec<_>>(),
            ["saved", "chain", "k"],
            "unused saves must still be declared"
        );
        for (label, plan) in [("control", &control_plan), ("unused", &unused_plan)] {
            assert!(
                plan.diagnostics.is_empty(),
                "{label}: unexpected diagnostics {:?}",
                plan.diagnostics
            );
            assert_eq!(
                write_surfaces(plan),
                ["o0".to_string(), "o1".to_string()],
                "{label}: live writes must keep their own surfaces"
            );
        }
        assert_eq!(
            step_shape(&unused_plan),
            step_shape(&control_plan),
            "the unused saves must not add or retarget steps"
        );
        assert_eq!(
            channel_pixels(&with_unused),
            channel_pixels(&control),
            "unused saves changed the rendered pixels"
        );

        // Non-vacuity: the earlier value is real, so calling it would paint a
        // different surface than the live o0 chain does.
        let saved_used = "search synth, filter\nseed 7\nlet saved = noise(seed: 64)\n\
                          saved().write(o0)\nsolid(color: #00ff00).write(o1)\nrender(o0)\n";
        let live_o0 = "search synth, filter\nseed 7\nnoise(seed: 5).write(o0)\n\
                       solid(color: #00ff00).write(o1)\nrender(o0)\n";
        assert_ne!(
            channel_pixels(saved_used),
            channel_pixels(live_o0),
            "the unused value is indistinguishable, so the check proves nothing"
        );
    }

    // --- a non-effect let that reuses a catalog effect name ---------------
    //
    // The pinned let-resolution contract keeps a catalog effect callable when a
    // plain value takes its name: the value substitutes only where the name is
    // read as a value, never where it is called as an effect. An effect-bound
    // let does the opposite: calling its name expands the bound effect.

    fn shadow_plan(search: &str, body: &str) -> RenderPlan {
        compile_dsl(
            &format!("search {search}\n{body}\nrender(o0)\n"),
            "let_non_effect_shadowing.dsl",
        )
        .unwrap_or_else(|err| panic!("{search} / {body:?} must compile: {err}"))
    }

    fn shadow_params(plan: &RenderPlan, effect_id: &str) -> BTreeMap<String, ParamValue> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .find_map(|step| match step {
                RenderStep::Effect {
                    effect_id: id,
                    params,
                    ..
                } if id == effect_id => Some(params.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected a {effect_id} step"))
    }

    #[test]
    fn let_non_effect_shadowing_number_keeps_the_effect_callable() {
        // Head call: `let noise = 0.5` still calls synth/noise, and the bound
        // value reads back as a plain number in its own argument.
        let plan = shadow_plan("synth", "let noise = 0.5\nnoise(scaleX: noise).write(o0)");
        // The bound value reaches the parameter (clamped to its min of 1), not
        // the effect's default of 75.
        assert_eq!(
            shadow_params(&plan, "synth/noise")["scaleX"],
            ParamValue::Float(1.0)
        );
        let plan = shadow_plan("synth", "let noise = 12.5\nnoise(scaleX: noise).write(o0)");
        assert_eq!(
            shadow_params(&plan, "synth/noise")["scaleX"],
            ParamValue::Float(12.5)
        );

        // After a dot: `let blur = 0.25` still calls filter/blur, and the value
        // rounds into its integer parameter like any other number.
        let plan = shadow_plan(
            "synth, filter",
            "let blur = 0.25\nnoise().blur(radiusX: blur).write(o0)",
        );
        assert_eq!(
            shadow_params(&plan, "filter/blur")["radiusX"],
            ParamValue::Int(0)
        );
    }

    #[test]
    fn let_non_effect_shadowing_color_keeps_the_effect_callable() {
        let plan = shadow_plan(
            "synth, filter",
            "let tint = #3366aa\nnoise().tint(color: tint).write(o0)",
        );
        let color = shadow_params(&plan, "filter/tint")["color"].clone();
        // Non-vacuity: the bound color reaches the effect, rather than the
        // effect's white default.
        assert_ne!(color, ParamValue::Vector(vec![1.0, 1.0, 1.0]));
        assert_eq!(color, ParamValue::Vector(vec![0.2, 0.4, 2.0 / 3.0]));
    }

    #[test]
    fn let_non_effect_shadowing_osc_and_array_keep_the_effect_callable() {
        // An oscillator value under an effect name is still an argument value,
        // and the effect still resolves.
        let plan = shadow_plan(
            "synth",
            "let noise = osc(type: sine, speed: 2)\nnoise(scaleX: noise).write(o0)",
        );
        assert!(matches!(
            shadow_params(&plan, "synth/noise")["scaleX"],
            ParamValue::Automation(_)
        ));

        // An array value under an effect name likewise.
        let plan = shadow_plan(
            "synth, filter",
            "let tint = [0.25, 0.5, 0.75]\nnoise().tint(color: tint).write(o0)",
        );
        assert_eq!(
            shadow_params(&plan, "filter/tint")["color"],
            ParamValue::Vector(vec![0.25, 0.5, 0.75])
        );
    }

    #[test]
    fn let_non_effect_shadowing_effect_bound_let_expands_at_head_and_chained() {
        // A generator bound by `let` expands at a chain head under its name.
        let plan = shadow_plan("synth", "let t = noise(scaleX: 20)\nt().write(o0)");
        assert_eq!(
            shadow_params(&plan, "synth/noise")["scaleX"],
            ParamValue::Float(20.0)
        );

        // A bound filter expands when chained after a dot.
        let plan = shadow_plan(
            "synth, filter",
            "let t = blur(radiusX: 2)\nnoise().t().write(o0)",
        );
        assert_eq!(
            shadow_params(&plan, "filter/blur")["radiusX"],
            ParamValue::Int(2)
        );

        // Non-vacuity: the expansion really carries the bound parameter, not
        // the catalog default (5).
        let plan = shadow_plan("synth, filter", "let t = blur()\nnoise().t().write(o0)");
        assert_eq!(
            shadow_params(&plan, "filter/blur")["radiusX"],
            ParamValue::Int(5)
        );
    }

    // `_seed` pins the seed of one draw. A literal whole number in range is
    // accepted; every other shape of value is rejected with S012, and a random
    // call in the seed position is rejected with S013 before S012 is reached.
    fn seed_plan(body: &str) -> RenderPlan {
        let source = format!("search synth, filter\nseed 5\n{body}\nrender(o0)");
        let plan = compile_dsl(&source, "seed_s012.dsl")
            .unwrap_or_else(|error| panic!("{body}: unexpected error {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "{body}: unexpected diagnostics {:?}",
            plan.diagnostics
        );
        plan
    }

    fn seed_of(body: &str) -> ParamValue {
        seed_plan(body)
            .chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .find_map(|step| match step {
                RenderStep::Effect { params, .. } => params.get("seed").cloned(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{body}: expected an effect step"))
    }

    fn seed_error(body: &str) -> DslError {
        compile_dsl(
            &format!("search synth, filter\nseed 5\n{body}"),
            "seed_s012.dsl",
        )
        .err()
        .unwrap_or_else(|| panic!("{body}: expected a diagnostic"))
    }

    #[test]
    fn seed_s012_rejects_non_integer_and_non_finite_literals() {
        // Fractional, non-finite, out-of-range, and non-numeric values all
        // report the same S012 contract on the argument itself.
        for (body, line) in [
            ("noise(_seed:1.5).write(o0)", 3),
            ("noise(_seed:1+0.5).write(o0)", 3),
            ("noise(_seed:3/2).write(o0)", 3),
            ("noise(_seed:-0.5).write(o0)", 3),
            ("noise(_seed:-3).write(o0)", 3),
            ("noise(_seed:0/0).write(o0)", 3),
            ("noise(_seed:1/0).write(o0)", 3),
            ("noise(_seed:1000000000000000000000000000000).write(o0)", 3),
            ("noise(_seed:4294967296).write(o0)", 3),
            ("noise(_seed:true).write(o0)", 3),
            ("noise(_seed:\"3\").write(o0)", 3),
            // No `randFloat` builtin ships in 2.x, so this name is not a random
            // call: it reaches the seed check as a non-numeric value and is S012.
            ("noise(_seed:randFloat(0,1)).write(o0)", 3),
        ] {
            let error = seed_error(body);
            assert!(
                error
                    .message
                    .starts_with("S012: _seed must be a whole number from 0 to 4294967295"),
                "{body}: {error}"
            );
            assert_eq!(error.line, line, "{body}");
        }
    }

    #[test]
    fn seed_s012_rejects_variable_identifiers_even_when_whole() {
        // A seed must be pinned in the source, so even a whole-number binding
        // is not accepted as a seed: an identifier never reaches the draw.
        for (body, line) in [
            ("let s = 2\nnoise(_seed:s).write(o0)", 4),
            ("let s = 2+3\nnoise(_seed:s).write(o0)", 4),
            ("let s = 1.5\nnoise(_seed:s).write(o0)", 4),
            ("let s = randInt(1,5)\nnoise(_seed:s).write(o0)", 4),
        ] {
            let error = seed_error(body);
            assert!(
                error
                    .message
                    .starts_with("S012: _seed must be a whole number from 0 to 4294967295"),
                "{body}: {error}"
            );
            assert_eq!(error.line, line, "{body}");
        }
        // A part's `use()` applies the same rule to its `_seed` override.
        for (body, line) in [
            ("part p {noise()}\nuse(p,_seed:1.5).write(o0)", 4),
            ("part p {noise()}\nlet s = 2\nuse(p,_seed:s).write(o0)", 5),
        ] {
            let error = seed_error(body);
            assert!(
                error.message.contains("S012: _seed must be a whole number"),
                "{body}: {error}"
            );
            assert_eq!(error.line, line, "{body}");
        }
    }

    #[test]
    fn seed_s012_random_seed_source_reports_s013() {
        // A random call may not choose the seed of the draw it sits in, so the
        // random form is S013 rather than S012, including inside arithmetic.
        for body in [
            "noise(_seed:randInt(1,5)).write(o0)",
            "noise(_seed:pick(1,2,3)).write(o0)",
            "noise(_seed:rand()).write(o0)",
            "noise(_seed:rand(0,1)).write(o0)",
            "noise(_seed:chance(0.5)).write(o0)",
            "noise(_seed:randColor(0,1,0.5)).write(o0)",
            "noise(_seed:choices(1,2)).write(o0)",
            "noise(_seed:randInt(1,5)+1).write(o0)",
        ] {
            let error = seed_error(body);
            assert!(
                error
                    .message
                    .starts_with("S013: A random call cannot set _seed"),
                "{body}: {error}"
            );
            assert_eq!(error.line, 3, "{body}");
        }
        let error = seed_error("part p {noise()}\nuse(p,_seed:randInt(1,5)).write(o0)");
        assert!(
            error
                .message
                .starts_with("S013: A random call cannot set _seed"),
            "{error}"
        );
        assert_eq!(error.line, 4);
    }

    // One effect step as the seed tests see it: the catalog id, the element's
    // own `_id:` (None when it has none), the seed it will draw with, and the
    // `_seed`-free parameter map.
    struct SeedStep {
        effect_id: String,
        element_id: Option<String>,
        seed: Option<i64>,
        params: BTreeMap<String, ParamValue>,
        explicit_params: Vec<String>,
        inherited_seeds: Vec<String>,
    }

    fn seed_steps(source: &str, label: &str) -> Vec<SeedStep> {
        let plan = compile_dsl(source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "{label}: unexpected diagnostics {:?}",
            plan.diagnostics
        );
        fn walk(steps: &[RenderStep], out: &mut Vec<SeedStep>) {
            for step in steps {
                if let RenderStep::Effect {
                    effect_id,
                    params,
                    element_id,
                    explicit_params,
                    inherited_seeds,
                    inline_chains,
                    ..
                } = step
                {
                    for name in params.keys() {
                        assert!(
                            !name.starts_with('_'),
                            "{effect_id}: private argument {name} leaked into params"
                        );
                    }
                    let seed = match params.get("seed") {
                        Some(ParamValue::Int(value)) => Some(i64::from(*value)),
                        Some(other) => panic!("{effect_id}: non-int seed {other:?}"),
                        None => None,
                    };
                    out.push(SeedStep {
                        effect_id: effect_id.clone(),
                        element_id: element_id.clone(),
                        seed,
                        params: params.clone(),
                        explicit_params: explicit_params.clone(),
                        inherited_seeds: inherited_seeds.clone(),
                    });
                    for inline in inline_chains {
                        walk(&inline.chain.steps, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for chain in &plan.chains {
            walk(&chain.steps, &mut out);
        }
        out
    }

    fn seeds(steps: &[SeedStep]) -> Vec<Option<i64>> {
        steps.iter().map(|step| step.seed).collect()
    }

    // Program-level `seed N` reaches every seed-carrying effect in the chain:
    // each occurrence draws its own value from N, so no effect keeps the
    // catalog default (1) and none is left unseeded.
    #[test]
    fn seed_inheritance_isolation_reaches_every_effect() {
        let seen = seed_steps(
            "search synth\nseed 210\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\n\
             cell().write(o2)\nnoise(scaleY: 3).write(o3)\nrender(o3)\n",
            "inherit_every_effect",
        );
        assert_eq!(
            seen.iter()
                .map(|step| step.effect_id.as_str())
                .collect::<Vec<_>>(),
            ["synth/noise", "synth/noise", "synth/cell", "synth/noise"]
        );
        assert_eq!(
            seeds(&seen),
            [Some(93), Some(82), Some(83), Some(83)],
            "every effect must inherit a value drawn from the program seed"
        );
        assert!(
            seeds(&seen).iter().all(|seed| seed.is_some()),
            "a seed-carrying effect must never fall back to unset"
        );
        // The same program seed repeated draws the same values, and a
        // different program seed draws different ones.
        assert_eq!(
            seeds(&seed_steps(
                "search synth\nseed 210\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\n\
                 cell().write(o2)\nnoise(scaleY: 3).write(o3)\nrender(o3)\n",
                "inherit_every_effect",
            )),
            seeds(&seen),
            "the same source must compile to the same inherited seeds"
        );
        assert_ne!(
            seeds(&seed_steps(
                "search synth\nseed 211\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\n\
                 cell().write(o2)\nnoise(scaleY: 3).write(o3)\nrender(o3)\n",
                "inherit_other_seed",
            )),
            seeds(&seen),
            "a different program seed must draw different values"
        );
        assert!(
            seen.iter()
                .all(|step| step.explicit_params.iter().all(|name| name != "seed")),
            "an inherited seed is not an explicit parameter: {:?}",
            seen.iter()
                .map(|step| step.explicit_params.clone())
                .collect::<Vec<_>>()
        );
        // The compiler must record which params it filled from the program
        // seed, and it must name only real params there: no private argument
        // may be tracked as inherited.
        assert!(
            seen.iter()
                .all(|step| step.inherited_seeds.iter().any(|name| name == "seed")),
            "every seed-carrying step must record its inherited seed: {:?}",
            seen.iter()
                .map(|step| step.inherited_seeds.clone())
                .collect::<Vec<_>>()
        );
        assert!(
            seen.iter().all(|step| step
                .inherited_seeds
                .iter()
                .all(|name| !name.starts_with('_'))),
            "no private argument may be inherited as a uniform"
        );
    }

    // `_seed: K` pins only the element that carries it. Its sibling keeps the
    // value it drew before the pin was added, on either side of the pinned
    // call, and the pinned element draws from K rather than from the program
    // seed.
    #[test]
    fn seed_inheritance_isolation_sibling_seed_override() {
        let control = seed_steps(
            "search synth\nseed 7\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\nrender(o1)\n",
            "pin_control",
        );
        let first_pinned = seed_steps(
            "search synth\nseed 7\nnoise(_seed: 99).write(o0)\n\
             noise(scaleX: 2).write(o1)\nrender(o1)\n",
            "pin_first",
        );
        let second_pinned = seed_steps(
            "search synth\nseed 7\nnoise().write(o0)\n\
             noise(scaleX: 2, _seed: 99).write(o1)\nrender(o1)\n",
            "pin_second",
        );
        assert_eq!(seeds(&control), [Some(8), Some(22)]);
        assert_eq!(
            first_pinned[1].seed, control[1].seed,
            "pinning the first sibling moved the second"
        );
        assert_eq!(
            second_pinned[0].seed, control[0].seed,
            "pinning the second moved the first"
        );
        assert_eq!(
            first_pinned[0].seed, second_pinned[1].seed,
            "the pin must draw the same value wherever it sits"
        );
        assert_ne!(
            first_pinned[0].seed, control[0].seed,
            "the pinned element must take the pin"
        );
        assert_ne!(
            second_pinned[1].seed, control[1].seed,
            "the pinned element must take the pin"
        );
        // `_seed: 99` under `seed 7` draws 32 for both positions, i.e. the
        // value of the pinned draw rather than the inherited one.
        assert_eq!(first_pinned[0].seed, Some(32));
        assert_eq!(second_pinned[1].seed, Some(32));
    }

    // Isolation of an added sibling draw, limited to what actually holds.
    //
    // Isolated: appending a sibling, and inserting a sibling of a *different*
    // catalog op ahead of an existing one, leave every existing effect's
    // inherited draw alone, because the draw key carries the catalog op plus
    // that op's own occurrence ordinal.
    //
    // NOT isolated, and asserted as such in
    // `seed_inheritance_isolation_unlabeled_insert_is_positional` below: an
    // unlabeled sibling of the *same* op inserted ahead of an existing one
    // renumbers that existing sibling, because an unlabeled element is named by
    // its per-op occurrence ordinal (`noise_1`, `noise_2`, ...). That ordinal
    // naming is what the frozen oracle in
    // `tests/fixtures/cpu-sync/seeded-agreement.json` pins (the `draws[].key`
    // strings are `synth.noise@noise_1`..`noise_3` with fixed `u` values), so it
    // is intended positional identity here, not a defect this patch can change
    // without rewriting the oracle. `_id:` is the stable handle: a labeled
    // element keeps its own draw across such an insert.
    // Deliberately scoped to append and different-op insert. A same-op
    // unlabeled insert is NOT covered here: it is positional and it moves the
    // later sibling, pinned in
    // `seed_inheritance_isolation_unlabeled_insert_is_positional` below.
    #[test]
    fn seed_inheritance_isolation_appended_sibling_keeps_seeds() {
        let control = seed_steps(
            "search synth\nseed 5\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\nrender(o1)\n",
            "add_control",
        );
        assert_eq!(seeds(&control), [Some(84), Some(42)]);

        let appended = seed_steps(
            "search synth\nseed 5\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\n\
             noise(scaleY: 3).write(o2)\nrender(o2)\n",
            "add_append",
        );
        assert_eq!(
            appended[0].seed, control[0].seed,
            "append moved the first sibling"
        );
        assert_eq!(
            appended[1].seed, control[1].seed,
            "append moved the second sibling"
        );
        assert_eq!(appended.len(), 3);
        assert!(
            appended[2].seed.is_some(),
            "the new sibling must inherit the program seed: {:?}",
            seeds(&appended)
        );

        let inserted = seed_steps(
            "search synth\nseed 5\nnoise(_id: \"a\").write(o0)\nnoise(scaleY: 3).write(o1)\n\
             noise(_id: \"b\", scaleX: 2).write(o2)\nrender(o2)\n",
            "add_insert",
        );
        let identified = seed_steps(
            "search synth\nseed 5\nnoise(_id: \"a\").write(o0)\n\
             noise(_id: \"b\", scaleX: 2).write(o1)\nrender(o1)\n",
            "add_identified",
        );
        assert_eq!(inserted.len(), 3);
        assert_eq!(identified.len(), 2);
        assert!(
            inserted[1].seed.is_some(),
            "the inserted sibling must inherit the program seed: {:?}",
            seeds(&inserted)
        );
        // Key on the element's own `_id:`, never the catalog id: `synth/noise`
        // names all three steps, so matching on it could only ever find the
        // first one and the comparison would pass on `None == None`.
        let keyed = |steps: &[SeedStep], id: &str| {
            let found: Vec<Option<i64>> = steps
                .iter()
                .filter(|step| step.element_id.as_deref() == Some(id))
                .map(|step| step.seed)
                .collect();
            assert_eq!(found.len(), 1, "expected exactly one element `{id}`");
            found[0]
        };
        assert_eq!(keyed(&inserted, "a"), Some(57));
        assert_eq!(keyed(&inserted, "b"), Some(31));
        assert_eq!(
            keyed(&inserted, "a"),
            keyed(&identified, "a"),
            "inserting between siblings moved element `a`"
        );
        assert_eq!(
            keyed(&inserted, "b"),
            keyed(&identified, "b"),
            "inserting between siblings moved element `b`"
        );
        // Non-vacuity: the two identified elements really do carry different
        // draws, so a `Some == Some` comparison cannot pass by coincidence.
        assert_ne!(keyed(&identified, "a"), keyed(&identified, "b"));
        assert!(
            identified
                .iter()
                .filter(|step| step.element_id.as_deref() == Some("a"))
                .count()
                == 1
                && inserted
                    .iter()
                    .filter(|step| step.element_id.is_none())
                    .count()
                    == 1,
            "the `_id:` handles must be carried on the steps themselves"
        );
        assert_eq!(
            seed_steps(
                "search synth\nseed 5\nnoise().write(o0)\nnoise(scaleX: 2).write(o1)\nrender(o1)\n",
                "add_control",
            )
            .iter()
            .map(|step| step.seed)
            .collect::<Vec<_>>(),
            seeds(&control),
            "the same source must compile to the same seeds"
        );
    }

    // The boundary the comment above names, asserted rather than assumed: a
    // same-op unlabeled sibling inserted ahead of an existing one renumbers the
    // later sibling (it moves from the second ordinal draw to the third), while
    // the earlier sibling and the pre-existing values of an append-only edit are
    // untouched. `_id:` is what keeps an element's draw fixed across such an
    // insert.
    #[test]
    fn seed_inheritance_isolation_unlabeled_insert_is_positional() {
        let control = seed_steps(
            r"search synth
seed 5
noise().write(o0)
noise(scaleX: 2).write(o1)
render(o1)
",
            "same_op_control",
        );
        let appended = seed_steps(
            r"search synth
seed 5
noise().write(o0)
noise(scaleX: 2).write(o1)
noise(scaleY: 3).write(o2)
render(o2)
",
            "same_op_append",
        );
        let inserted = seed_steps(
            r"search synth
seed 5
noise().write(o0)
noise(scaleY: 3).write(o2)
noise(scaleX: 2).write(o1)
render(o1)
",
            "same_op_insert",
        );
        assert_eq!(seeds(&control), [Some(84), Some(42)]);
        assert_eq!(appended.len(), 3);
        assert_eq!(inserted.len(), 3);
        // Append-only: no existing draw moves.
        assert_eq!(seeds(&appended)[..2], seeds(&control)[..]);
        // Inserting a different effect between them also leaves both alone.
        let neighbour = seed_steps(
            r"search synth
seed 5
noise().write(o0)
cell().write(o3)
noise(scaleX: 2).write(o1)
render(o1)
",
            "same_op_neighbour",
        );
        assert_eq!(seeds(&neighbour), [Some(84), Some(91), Some(42)]);
        // Same-op insert: the leading sibling is unmoved, the inserted element
        // takes the ordinal value the existing sibling used to draw, and that
        // existing sibling is pushed onto the third value an append would have
        // drawn.
        assert_eq!(inserted[0].seed, control[0].seed);
        assert_eq!(inserted[1].seed, control[1].seed);
        assert_eq!(inserted[2].seed, appended[2].seed);
        assert_ne!(
            inserted[2].seed, control[1].seed,
            "documented boundary: a same-op insert renumbers the later sibling"
        );
        // That boundary is deterministic, not flaky: recompiling the inserted
        // program reproduces the same three values and the same param maps.
        let inserted_again = seed_steps(
            r"search synth
seed 5
noise().write(o0)
noise(scaleY: 3).write(o2)
noise(scaleX: 2).write(o1)
render(o1)
",
            "same_op_insert",
        );
        assert_eq!(seeds(&inserted_again), seeds(&inserted));
        assert_eq!(
            inserted_again
                .iter()
                .map(|step| step.params.clone())
                .collect::<Vec<_>>(),
            inserted
                .iter()
                .map(|step| step.params.clone())
                .collect::<Vec<_>>(),
            "a recompile must reproduce every parameter, not just the seed"
        );
        // Identity, not position, is what stays fixed: labeling both siblings
        // keeps their draws identical across the same insert.
        let identified = seed_steps(
            r#"search synth
seed 5
noise(_id: "a").write(o0)
noise(_id: "b", scaleX: 2).write(o1)
render(o1)
"#,
            "same_op_ids_control",
        );
        let identified_insert = seed_steps(
            r#"search synth
seed 5
noise(_id: "a").write(o0)
noise(scaleY: 3).write(o2)
noise(_id: "b", scaleX: 2).write(o1)
render(o1)
"#,
            "same_op_ids_insert",
        );
        assert_eq!(identified_insert.len(), 3);
        assert_eq!(
            identified_insert[2].seed, identified[1].seed,
            "an `_id:` sibling must keep its draw across a same-op insert"
        );
        assert_eq!(identified_insert[0].seed, identified[0].seed);
    }

    // `_seed` is a compiler-only argument: it never survives into the effect
    // params or the explicit-parameter list, and the value it pins is the value
    // the effect draws with.
    #[test]
    fn seed_inheritance_isolation_leaves_no_seed_uniform() {
        let seen = seed_steps(
            "search synth\nseed 7\nnoise(_seed: 5).write(o0)\n\
             noise(scaleX: 2).write(o1)\nrender(o1)\n",
            "no_leak",
        );
        // `_seed: 5` under `seed 7` draws 61, the pinned seed itself.
        assert_eq!(seen[0].seed, Some(61), "the pin must be the drawn seed");
        assert_eq!(seen[1].seed, Some(22), "the sibling keeps its own draw");
        for step in &seen {
            assert!(
                !step.params.contains_key("_seed"),
                "{}: the `_seed` argument must not reach the effect params",
                step.effect_id
            );
            assert!(
                !step.explicit_params.iter().any(|name| name == "_seed"),
                "{}: the `_seed` argument must not be an explicit param",
                step.effect_id
            );
            assert!(
                !step.params.contains_key("_id"),
                "{}: the `_id` argument must not reach the effect params",
                step.effect_id
            );
        }
        // The pinned seed is not a uniform across effects: the pinned value and
        // the sibling's inherited value differ, and the pin does not spread.
        assert_ne!(seen[0].seed, seen[1].seed);
        // A different pin draws a different value, so the pin really drives the
        // draw rather than both landing on one seed.
        let other_pin = seed_steps(
            "search synth\nseed 7\nnoise(_seed: 6).write(o0)\n\
             noise(scaleX: 2).write(o1)\nrender(o1)\n",
            "no_leak_other_pin",
        );
        assert_ne!(other_pin[0].seed, seen[0].seed, "pins must differ");
        assert_eq!(
            other_pin[1].seed, seen[1].seed,
            "changing the pin must not move the sibling"
        );
    }

    #[test]
    fn seed_s012_integer_literals_compile_and_draw_deterministically() {
        // Accepted integer literals reach the draw and replace the inherited
        // seed, so the same source twice is identical and a pinned seed differs
        // from both the inherited draw and another pinned seed.
        assert_eq!(seed_of("noise(_seed:0).write(o0)"), ParamValue::Int(86));
        assert_eq!(seed_of("noise(_seed:9).write(o0)"), ParamValue::Int(92));
        assert_eq!(seed_of("noise(_seed:2+3).write(o0)"), ParamValue::Int(61));
        assert_eq!(seed_of("noise(_seed:2*0.5).write(o0)"), ParamValue::Int(36));
        assert_eq!(
            seed_of("noise(_seed:4294967295).write(o0)"),
            ParamValue::Int(17)
        );
        assert_eq!(
            seed_of("noise().write(o0)"),
            ParamValue::Int(84),
            "the inherited seed is a different draw"
        );

        // Seeded draws repeat exactly, at both parameter and pixel level.
        for body in [
            "noise(_seed:0).write(o0)",
            "noise(_seed:9).write(o0)",
            "noise(_seed:2+3).write(o0)",
        ] {
            let source = format!("search synth\nseed 5\n{body}\nrender(o0)");
            let pixels = channel_pixels(&source);
            assert_eq!(pixels.len(), 2 * 4, "{body}: unexpected pixel count");
            assert_eq!(
                pixels,
                channel_pixels(&source),
                "{body}: pixels are not stable"
            );
            assert_eq!(
                seed_of(body),
                seed_of(body),
                "{body}: params are not stable"
            );
        }
        for (left, right) in [
            ("noise(_seed:0).write(o0)", "noise(_seed:9).write(o0)"),
            ("noise(_seed:0).write(o0)", "noise().write(o0)"),
        ] {
            assert_ne!(
                channel_pixels(&format!("search synth\nseed 5\n{left}\nrender(o0)")),
                channel_pixels(&format!("search synth\nseed 5\n{right}\nrender(o0)")),
                "{left} vs {right}: the seeds must paint differently"
            );
        }
    }
}

// Surface read/write diagnostics and pass isolation for the 2.x contract:
// which target errors are compile errors, which only fail at render time, and
// that repeated writes of one output stay deterministic.
#[cfg(test)]
mod surface_diagnostics_tests {
    use super::{RenderStep, compile_plan};
    use crate::renderer::{CpuRenderer, RenderError, RenderOptions};

    fn options() -> RenderOptions {
        RenderOptions {
            width: 2,
            height: 1,
            seed: 3,
            ..RenderOptions::default()
        }
    }

    fn pixel(source: &str) -> [u8; 4] {
        let mut renderer = CpuRenderer::new().expect("renderer");
        let result = renderer.render(source, &options()).expect("render");
        let rgba = result.surface.to_rgba8();
        [rgba[0], rgba[1], rgba[2], rgba[3]]
    }

    fn write_targets(source: &str) -> Vec<String> {
        let plan = compile_plan(source, "<test>").expect("compiled");
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Write { surface, .. } => Some(surface.clone()),
                _ => None,
            })
            .collect()
    }

    // read(o0) after a write to o0 is valid feedback and passes its pixels on;
    // reading a surface nobody wrote compiles and fails only at render time,
    // naming the surface that was never written.
    #[test]
    fn surface_diagnostics_read_feedback_passes_and_unwritten_read_fails_at_render() {
        let feedback =
            "search synth\nsolid(color: #ff0000).write(o0)\nread(o0).write(o1)\nrender(o1)\n";
        let plan = compile_plan(feedback, "<test>").expect("feedback compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(pixel(feedback), [255, 0, 0, 255]);

        let unwritten =
            "search synth\nsolid(color: #ff0000).write(o0)\nread(o1).write(o2)\nrender(o2)\n";
        let plan = compile_plan(unwritten, "<test>").expect("unwritten read compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        let mut renderer = CpuRenderer::new().expect("renderer");
        let err = renderer
            .render(unwritten, &options())
            .expect_err("unwritten read must fail at render time");
        assert!(
            matches!(err, RenderError::UnwrittenSurface { ref surface } if surface == "o1"),
            "unexpected error: {err}"
        );
    }

    // Only o0 through o7 are surfaces: any other read/write target is a compile
    // error at the call, and the placement errors keep their own message.
    #[test]
    fn surface_diagnostics_rejects_non_surface_targets_and_misplaced_io() {
        for (source, message, line, column) in [
            (
                "search synth\nsolid().write(buf)\nrender(o0)\n",
                "write(surface) requires a surface reference o0 through o7",
                2,
                9,
            ),
            (
                "search synth\nsolid().write(5)\nrender(o0)\n",
                "write(surface) requires a surface reference o0 through o7",
                2,
                9,
            ),
            (
                "search synth\nread(missing).write(o0)\nrender(o0)\n",
                "read(surface) requires a surface reference o0 through o7",
                2,
                1,
            ),
            (
                "search synth\nread(5).write(o0)\nrender(o0)\n",
                "read(surface) requires a surface reference o0 through o7",
                2,
                1,
            ),
            (
                "search synth\nsolid().write(o0)\nread(missing).write(o1)\nrender(o1)\n",
                "read(surface) requires a surface reference o0 through o7",
                3,
                1,
            ),
        ] {
            let err = compile_plan(source, "<test>").expect_err(source);
            assert_eq!(err.message, message, "{source:?}");
            assert_eq!((err.line, err.column), (line, column), "{source:?}");
        }

        // Placement errors do not depend on the target being a surface.
        for (source, message) in [
            (
                "search synth\nsolid().write(o0)\nread(o0).read(o0).write(o1)\nrender(o1)\n",
                "read(surface) must begin a chain",
            ),
            (
                "search synth\nwrite(o0)\nrender(o0)\n",
                "write(surface) requires a current image",
            ),
        ] {
            let err = compile_plan(source, "<test>").expect_err(source);
            assert_eq!(err.message, message, "{source:?}");
        }
    }

    // Writing one output from several chains is legal without diagnostics and
    // the last chain to write it wins, deterministically, over fresh renders.
    #[test]
    fn surface_diagnostics_duplicate_output_writes_are_clean_and_last_wins() {
        let twice = "search synth\nsolid(color: #ff0000).write(o0)\nsolid(color: #00ff00).write(o0)\nrender(o0)\n";
        let plan = compile_plan(twice, "<test>").expect("duplicate writes compile");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(plan.render_surface, "o0");
        assert_eq!(write_targets(twice), ["o0", "o0"]);
        assert_eq!(pixel(twice), [0, 255, 0, 255]);

        let thrice = "search synth\nsolid(color: #ff0000).write(o0)\nsolid(color: #00ff00).write(o0)\nsolid(color: #0000ff).write(o0)\nrender(o0)\n";
        let plan = compile_plan(thrice, "<test>").expect("duplicate writes compile");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(pixel(thrice), [0, 0, 255, 255]);
        assert_eq!(pixel(thrice), [0, 0, 255, 255]);
    }

    // A let-bound chain used as a write target writes only the hidden inline
    // surface it expands to, so it cannot overwrite o0 or o1.
    #[test]
    fn surface_diagnostics_named_surface_write_stays_off_the_output_surfaces() {
        let named = "search synth\nlet buf = solid(color: #ff0000)\nsolid(color: #00ff00).write(buf)\nrender(o1)\n";
        let plan = compile_plan(named, "<test>").expect("named surface write compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        let targets = write_targets(named);
        assert!(
            targets.iter().any(|target| target.starts_with("inline:")),
            "{targets:?}"
        );
        assert!(
            !targets
                .iter()
                .any(|target| target == "o0" || target == "o1"),
            "{targets:?}"
        );

        let mut renderer = CpuRenderer::new().expect("renderer");
        let err = renderer
            .render(named, &options())
            .expect_err("o1 stays unwritten");
        assert!(
            matches!(err, RenderError::UnwrittenSurface { ref surface } if surface == "o1"),
            "unexpected error: {err}"
        );
    }

    // A labelled feedback step's self-texture key is pinned to its `_id`, so
    // inserting an unrelated statement or chain step ahead of it moves the
    // physical node index without moving the key. An unlabelled feedback has no
    // state key at all and is identified only by that node index, which the
    // insertion shifts, and each further label keeps its own independent key.
    fn feedback_steps(source: &str) -> Vec<(Option<String>, Option<usize>, Option<String>)> {
        let plan = compile_plan(source, "feedback_reorder.dsl")
            .unwrap_or_else(|error| panic!("compile {source:?}: {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "{source:?}: got {:?}",
            plan.diagnostics
        );
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Effect {
                    effect_id,
                    element_id,
                    step_index,
                    state_key,
                    ..
                } if effect_id == "filter/feedback" => {
                    Some((element_id.clone(), *step_index, state_key.clone()))
                }
                _ => None,
            })
            .collect()
    }

    const HERO_KEY: &str = "id_hero@filter.feedback";
    const HERO2_KEY: &str = "id_hero2@filter.feedback";

    #[test]
    fn labelled_feedback_state_key_survives_reorder() {
        let base = "search synth, filter\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nrender(o0)\n";
        // An unrelated statement inserted before the feedback shifts every
        // node index after it.
        let extra_statement = "search synth, filter\nnoise(seed: 1).write(o1)\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nrender(o0)\n";
        // An extra chain step ahead of the feedback shifts its node index
        // without changing the statement order.
        let extra_step = "search synth, filter\nnoise().blur().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nrender(o0)\n";

        let base = feedback_steps(base);
        assert_eq!(
            base,
            vec![(Some("hero".into()), Some(1), Some(HERO_KEY.into()))]
        );
        for shifted_source in [extra_statement, extra_step] {
            let shifted = feedback_steps(shifted_source);
            let label = shifted
                .iter()
                .find(|(id, _, _)| id.as_deref() == Some("hero"))
                .unwrap_or_else(|| {
                    panic!("no labelled feedback in {shifted_source:?}: {shifted:?}")
                });
            assert_eq!(
                label.2.as_deref(),
                Some(HERO_KEY),
                "the labelled key must stay pinned to the id across the reorder: {shifted:?}"
            );
            assert_ne!(
                label.1, base[0].1,
                "the reorder must move the node index for the key-pinning check to mean anything"
            );
        }

        let base_plan = compile_plan(
            "search synth, filter\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nrender(o0)\n",
            "feedback_reorder.dsl",
        )
        .expect("compile the unshifted program");
        let shifted_plan = compile_plan(extra_statement, "feedback_reorder.dsl")
            .expect("compile the shifted program");
        assert_eq!(
            base_plan.element_keys.get("hero"),
            shifted_plan.element_keys.get("hero"),
            "the labelled element keeps one key across the reorder"
        );
        assert_eq!(
            shifted_plan
                .element_keys
                .get("hero")
                .map(|key| key.key.as_str()),
            Some(HERO_KEY)
        );
    }

    #[test]
    fn unlabelled_feedback_shifts_by_node_index_and_labels_stay_independent() {
        let first =
            "search synth, filter\nnoise().feedback(iterationCount: 1).write(o0)\nrender(o0)\n";
        let shifted = "search synth, filter\nnoise(seed: 1).write(o1)\nnoise().feedback(iterationCount: 1).write(o0)\nrender(o0)\n";
        // With no label the feedback carries no state key and is known only by
        // its node index.
        let first = feedback_steps(first);
        let shifted = feedback_steps(shifted);
        assert_eq!(first, vec![(None, Some(1), None)]);
        assert_eq!(shifted, vec![(None, Some(3), None)]);
        assert_ne!(
            first[0].1, shifted[0].1,
            "the unlabelled feedback must move with its node index"
        );
        // An extra chain step ahead of it is the other reorder shape: the
        // unlabelled feedback still carries no key and moves by node index.
        let extra_step = "search synth, filter\nnoise().blur().feedback(iterationCount: 1).write(o0)\nrender(o0)\n";
        assert_eq!(feedback_steps(extra_step), vec![(None, Some(2), None)]);

        let two_labels = "search synth, filter\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nnoise().feedback(_id: \"hero2\", iterationCount: 1).write(o1)\nrender(o1)\n";
        let shifted_two = "search synth, filter\nnoise(seed: 1).write(o1)\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nnoise().feedback(_id: \"hero2\", iterationCount: 1).write(o1)\nrender(o1)\n";
        let expected = vec![
            (Some("hero".into()), Some(1), Some(HERO_KEY.into())),
            (Some("hero2".into()), Some(4), Some(HERO2_KEY.into())),
        ];
        assert_eq!(feedback_steps(two_labels), expected);
        // Both labels keep their own key after the insertion; neither key
        // collapses onto the other or onto a node index.
        let shifted_keys: Vec<(Option<String>, Option<String>)> = feedback_steps(shifted_two)
            .into_iter()
            .map(|(id, _, key)| (id, key))
            .collect();
        assert_eq!(
            shifted_keys,
            vec![
                (Some("hero".into()), Some(HERO_KEY.into())),
                (Some("hero2".into()), Some(HERO2_KEY.into())),
            ]
        );
        assert_ne!(HERO_KEY, HERO2_KEY);

        let plan = compile_plan(two_labels, "feedback_reorder.dsl").expect("compile two labels");
        assert_eq!(
            plan.element_keys.get("hero").map(|key| key.key.as_str()),
            Some(HERO_KEY)
        );
        assert_eq!(
            plan.element_keys.get("hero2").map(|key| key.key.as_str()),
            Some(HERO2_KEY)
        );
    }
}

#[cfg(test)]
mod let_id_keys_tests {
    use super::*;

    // ---- `_id` key isolation across let-bound effect chains ----

    fn let_id_keys_plan(source: &str, label: &str) -> RenderPlan {
        compile_dsl(source, label)
            .unwrap_or_else(|error| panic!("{label}: expected a compiled plan, got {error}"))
    }

    fn let_id_keys_inline_keys(step: &RenderStep) -> Vec<String> {
        let RenderStep::Effect { inline_chains, .. } = step else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        for inline in inline_chains {
            for inner in &inline.chain.steps {
                if let RenderStep::Effect {
                    state_key: Some(key),
                    ..
                } = inner
                {
                    keys.push(key.clone());
                }
            }
        }
        keys
    }

    // Every stored key in plan order, including keys held by the inline chains
    // that chain arguments compile into.
    fn let_id_keys_all(plan: &RenderPlan, label: &str) -> Vec<String> {
        let mut keys = Vec::new();
        for chain in &plan.chains {
            for step in &chain.steps {
                if let RenderStep::Effect {
                    effect_id,
                    element_id,
                    step_index,
                    state_key: Some(key),
                    ..
                } = step
                {
                    let index = step_index.unwrap_or_else(|| {
                        panic!("{label}: effect {effect_id} has a key but no step index")
                    });
                    assert_eq!(
                        *key,
                        state_key_for_step(index, element_id.as_deref(), Some(effect_id.as_str())),
                        "{label}: key of {effect_id} disagrees with its element id"
                    );
                    keys.push(key.clone());
                }
                keys.extend(let_id_keys_inline_keys(step));
            }
        }
        keys
    }

    fn let_id_keys_of<'a>(keys: &'a [String], id: &str) -> Vec<&'a str> {
        let prefix = format!("id_{id}@");
        keys.iter()
            .map(String::as_str)
            .filter(|key| key.starts_with(&prefix))
            .collect()
    }

    // Two distinct `_id` strings meet in one let-bound chain: `a` on the
    // generator held by the let, `i` on the filter applied at the use. Each key
    // must anchor only its own step, and the unlabelled write stays off the id
    // namespace.
    #[test]
    fn let_id_keys_distinct_ids_stay_isolated_in_one_chain() {
        let source = "search synth, filter, mixer\n\
                      let a = noise(_id: \"a\")\n\
                      a().invert(_id: \"i\").write(o0)\n\
                      render(o0)\n";
        let plan = let_id_keys_plan(source, "let_id_keys one chain");
        assert!(
            plan.diagnostics.is_empty(),
            "let_id_keys one chain: {:?}",
            plan.diagnostics
        );
        let keys = let_id_keys_all(&plan, "let_id_keys one chain");
        assert_eq!(keys, ["id_a@synth.noise", "id_i@filter.invert"], "{keys:?}");
        assert_ne!(
            let_id_keys_of(&keys, "a")[0],
            let_id_keys_of(&keys, "i")[0],
            "let_id_keys one chain: {keys:?}"
        );
    }

    // One unlabelled let used twice, each use writing its own `_id`: the two
    // use-site labels stay separate, and neither use inherits or overwrites the
    // sibling's key.
    #[test]
    fn let_id_keys_multiple_uses_of_one_let_keep_their_own_keys() {
        let source = "search synth, filter\n\
                      let a = noise\n\
                      a(_id: \"x\").write(o0)\n\
                      a(_id: \"y\").invert(_id: \"z\").write(o1)\n\
                      render(o0)\n";
        let plan = let_id_keys_plan(source, "let_id_keys multiple uses");
        assert!(
            plan.diagnostics.is_empty(),
            "let_id_keys multiple uses: {:?}",
            plan.diagnostics
        );
        let keys = let_id_keys_all(&plan, "let_id_keys multiple uses");
        assert_eq!(let_id_keys_of(&keys, "x"), ["id_x@synth.noise"], "{keys:?}");
        assert_eq!(let_id_keys_of(&keys, "y"), ["id_y@synth.noise"], "{keys:?}");
        assert_eq!(
            let_id_keys_of(&keys, "z"),
            ["id_z@filter.invert"],
            "{keys:?}"
        );
        assert_ne!(
            let_id_keys_of(&keys, "x")[0],
            let_id_keys_of(&keys, "y")[0],
            "let_id_keys multiple uses: {keys:?}"
        );
        assert_eq!(keys.len(), 3, "let_id_keys multiple uses: {keys:?}");
    }

    // Sibling lets hold different written `_id` strings, so each keeps its own
    // origin and its own key: no S011, no S010, and no first-one-wins.
    #[test]
    fn let_id_keys_sibling_lets_do_not_share_an_origin_or_a_key() {
        let source = "search synth, mixer\n\
                      let left = noise(_id: \"left\")\n\
                      let right = perlin(_id: \"right\")\n\
                      left().write(o0)\n\
                      right().write(o1)\n\
                      render(o0)\n";
        let plan = let_id_keys_plan(source, "let_id_keys sibling lets");
        assert!(
            plan.diagnostics.is_empty(),
            "let_id_keys sibling lets: {:?}",
            plan.diagnostics
        );
        let keys = let_id_keys_all(&plan, "let_id_keys sibling lets");
        assert_eq!(
            let_id_keys_of(&keys, "left"),
            ["id_left@synth.noise"],
            "{keys:?}"
        );
        assert_eq!(
            let_id_keys_of(&keys, "right"),
            ["id_right@synth.perlin"],
            "{keys:?}"
        );
        assert_ne!(
            let_id_keys_of(&keys, "left")[0],
            let_id_keys_of(&keys, "right")[0],
            "let_id_keys sibling lets: {keys:?}"
        );
    }

    // A `_id` on a let-held single-call chain keeps its own key inside the
    // inline chain that a chain argument compiles into, separate from the
    // `_id` on the consuming chain and from the let's other uses.
    #[test]
    fn let_id_keys_nested_argument_keeps_its_own_key() {
        let source = "search synth, filter, mixer\n\
                      let tex = perlin(_id: \"n\")\n\
                      solid().blendMode(blendTex: tex()).invert(_id: \"i\").write(o0)\n\
                      render(o0)\n";
        let plan = let_id_keys_plan(source, "let_id_keys nested argument");
        assert!(
            plan.diagnostics.is_empty(),
            "let_id_keys nested argument: {:?}",
            plan.diagnostics
        );
        let keys = let_id_keys_all(&plan, "let_id_keys nested argument");
        assert_eq!(
            let_id_keys_of(&keys, "n"),
            ["id_n@synth.perlin"],
            "{keys:?}"
        );
        assert_eq!(
            let_id_keys_of(&keys, "i"),
            ["id_i@filter.invert"],
            "{keys:?}"
        );
    }

    // The same let-bound `_id` reached by two uses would put one key on two
    // effects, so the compiler refuses it: distinct keys are the only way to
    // reuse a let, and a shared key never compiles.
    #[test]
    fn let_id_keys_reused_let_label_is_refused_not_collided() {
        let source = "search synth\n\
                      let a = noise(_id: \"a\")\n\
                      a().write(o0)\n\
                      a().write(o1)\n\
                      render(o0)\n";
        let error = compile_dsl(source, "let_id_keys reused label")
            .err()
            .unwrap_or_else(|| {
                panic!("let_id_keys reused label: reusing a let `_id` twice must be refused")
            });
        assert_eq!(
            error.message,
            "S011: _id: \"a\" is in a 'let' value used more than once, so its uses would share one id",
            "let_id_keys reused label"
        );
        assert_eq!(
            (error.line, error.column),
            (2, 20),
            "let_id_keys reused label: {}",
            error.message
        );
    }
}

// Multi-output `clear(oN)` contract: the 2.x catalog has no bare `clear()`
// builtin, so clearing an output is a write of a fully transparent `solid`
// (`alpha: 0`) to that surface. Writing one cleared surface must not disturb
// the execution paths of the other outputs, and a chain that only feeds a
// cleared output must not drop, retarget or resurrect the live chains.
#[cfg(test)]
mod multi_output_clear_tests {
    use super::*;

    fn options() -> crate::renderer::RenderOptions {
        crate::renderer::RenderOptions {
            width: 2,
            height: 1,
            seed: 3,
            ..crate::renderer::RenderOptions::default()
        }
    }

    fn clear_pixels(source: &str) -> Vec<u8> {
        let mut renderer = crate::renderer::CpuRenderer::new().expect("renderer");
        renderer
            .render(source, &options())
            .unwrap_or_else(|error| panic!("render failed: {error:?}"))
            .surface
            .to_rgba8()
    }

    fn clear_pixel(source: &str) -> [u8; 4] {
        let rgba = clear_pixels(source);
        [rgba[0], rgba[1], rgba[2], rgba[3]]
    }

    fn clear_writes(plan: &RenderPlan) -> Vec<String> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Write { surface, .. } => Some(surface.clone()),
                _ => None,
            })
            .collect()
    }

    fn clear_reads(plan: &RenderPlan) -> Vec<String> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .filter_map(|step| match step {
                RenderStep::Read { surface, .. } => Some(surface.clone()),
                _ => None,
            })
            .collect()
    }

    // o0 is painted red and then cleared; other outputs are only reachable
    // through their own chains.
    const CLEARED_O0: &str = "search synth\n\
         solid(color: #ff0000).write(o0)\n\
         solid(color: #000000, alpha: 0).write(o0)\n";

    const PAINTED_O0: &str = "search synth\nsolid(color: #ff0000).write(o0)\n";

    const LIVE_O1: &str = "solid(color: #00ff00).write(o1)\n";

    fn multi_output_clear_program() -> String {
        format!("{CLEARED_O0}{LIVE_O1}render(o1)\n")
    }

    #[test]
    fn multi_output_clear_of_o0_keeps_the_o1_chain_intact() {
        let cleared = multi_output_clear_program();
        let control = format!("{PAINTED_O0}{LIVE_O1}render(o1)\n");
        let plan = compile_dsl(&cleared, "multi-output-clear").expect("clear program compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(plan.render_surface, "o1");
        assert_eq!(
            clear_writes(&plan),
            ["o0".to_string(), "o0".to_string(), "o1".to_string()],
            "the clear must rewrite o0 and leave the o1 chain alone"
        );
        assert_eq!(
            clear_reads(&plan),
            Vec::<String>::new(),
            "clearing an output must not introduce a read"
        );
        assert_eq!(
            clear_pixel(&cleared),
            [0, 255, 0, 255],
            "the o1 chain no longer paints its own surface"
        );
        assert_eq!(
            clear_pixels(&cleared),
            clear_pixels(&control),
            "clearing o0 changed the unrelated o1 output"
        );
    }

    #[test]
    fn multi_output_clear_reaches_only_the_target_it_names() {
        let cleared_o0 = format!("{CLEARED_O0}{LIVE_O1}render(o0)\n");
        let solid_o0 = format!("{PAINTED_O0}{LIVE_O1}render(o0)\n");
        let cleared_o1 = format!("{CLEARED_O0}{LIVE_O1}render(o1)\n");

        // The clear lands on o0: the rendered o0 becomes transparent instead of
        // the red the same program paints when the clear is absent.
        assert_eq!(
            clear_pixel(&solid_o0),
            [255, 0, 0, 255],
            "control o0 must be opaque red"
        );
        let cleared_o0_pixel = clear_pixel(&cleared_o0);
        assert_ne!(
            cleared_o0_pixel,
            clear_pixel(&solid_o0),
            "clear(o0) did not reach the o0 render target"
        );
        assert_eq!(
            cleared_o0_pixel[3], 0,
            "a cleared o0 must be fully transparent, got {cleared_o0_pixel:?}"
        );

        // The same program rendered through o1 is untouched by the o0 clear.
        assert_eq!(
            clear_pixel(&cleared_o1),
            [0, 255, 0, 255],
            "clear(o0) leaked into the o1 render target"
        );
    }

    #[test]
    fn multi_output_clear_dead_chain_reading_the_cleared_surface_is_clean() {
        // A chain that consumes the cleared o0 is dead weight for the live o1
        // output: it must see the post-clear pixels rather than resurrecting
        // the red the paint step wrote before the clear, and it must not abort
        // the other chains.
        let source = format!("{CLEARED_O0}read(o0).write(o1)\n{LIVE_O1}render(o1)\n");
        let plan = compile_dsl(&source, "multi-output-clear").expect("dead chain compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(
            clear_reads(&plan),
            ["o0".to_string()],
            "the only read in the program is the dead chain's"
        );
        assert_eq!(
            clear_writes(&plan),
            [
                "o0".to_string(),
                "o0".to_string(),
                "o1".to_string(),
                "o1".to_string()
            ],
            "the dead chain's write must stay on its own output"
        );
        assert_eq!(plan.render_surface, "o1");

        // o1 was painted twice; the last write wins and still paints green.
        assert_eq!(
            clear_pixel(&source),
            [0, 255, 0, 255],
            "the dead chain clobbered the live o1 output"
        );

        // Rendering the dead chain's own target shows the cleared pixels, not
        // the pre-clear red.
        let dead_only = format!("{CLEARED_O0}read(o0).write(o1)\nrender(o1)\n");
        let dead_pixel = clear_pixel(&dead_only);
        assert_eq!(
            dead_pixel[3], 0,
            "the dead chain resurrected the pre-clear o0 pixels: {dead_pixel:?}"
        );
        let painted_only = format!("{PAINTED_O0}read(o0).write(o1)\nrender(o1)\n");
        assert_eq!(
            clear_pixel(&painted_only),
            [255, 0, 0, 255],
            "control read-back must pass the painted red through"
        );
        assert_ne!(
            dead_pixel,
            clear_pixel(&painted_only),
            "the dead chain ignored the clear applied to its source"
        );
    }

    #[test]
    fn multi_output_clear_leaves_every_other_output_path_alive() {
        // o0 cleared, o1..o7 each painted on their own chain: every one of
        // them still renders its own colour.
        for (name, colour, expected) in [
            ("o1", "#00ff00", [0, 255, 0, 255]),
            ("o2", "#ff0000", [255, 0, 0, 255]),
            ("o3", "#00ff00", [0, 255, 0, 255]),
            ("o4", "#ff0000", [255, 0, 0, 255]),
            ("o5", "#00ff00", [0, 255, 0, 255]),
            ("o6", "#ff0000", [255, 0, 0, 255]),
            ("o7", "#00ff00", [0, 255, 0, 255]),
        ] {
            let source =
                format!("{CLEARED_O0}solid(color: {colour}).write({name})\nrender({name})\n");
            let plan =
                compile_dsl(&source, "multi-output-clear").expect("per-output clear compiles");
            assert_eq!(plan.render_surface, name);
            assert_eq!(
                clear_writes(&plan).last().map(String::as_str),
                Some(name),
                "the clear retargeted the {name} chain"
            );
            assert_eq!(
                clear_pixel(&source),
                expected,
                "{name} lost its execution path after clear(o0)"
            );
        }

        // Rendering the cleared o0 itself is transparent, so o0's own path is
        // the one the clear owns.
        let cleared_o0 = format!("{CLEARED_O0}render(o0)\n");
        assert_eq!(clear_pixel(&cleared_o0)[3], 0, "o0 must stay cleared");
    }
}

#[cfg(test)]
mod skipped_inline_starter_tests {
    use super::*;

    fn skipped_inline_starter_plan(source: &str, label: &str) -> RenderPlan {
        compile_dsl(source, label)
            .unwrap_or_else(|error| panic!("{label}: expected a compiled plan, got {error}"))
    }

    // The step spine of the plan, with locations dropped: two programs that
    // describe the same work must compare equal here.
    fn skipped_inline_starter_steps(plan: &RenderPlan) -> Vec<String> {
        let mut spine = Vec::new();
        for chain in &plan.chains {
            for step in &chain.steps {
                spine.push(match step {
                    RenderStep::Read { surface, .. } => format!("read {surface}"),
                    RenderStep::Write { surface, .. } => format!("write {surface}"),
                    RenderStep::Effect {
                        effect_id,
                        params,
                        surface_params,
                        explicit_params,
                        inline_starter,
                        inline_chains,
                        ..
                    } => format!(
                        "{effect_id} inline={inline_starter} params={params:?} \
                         surfaces={surface_params:?} explicit={explicit_params:?} \
                         inline_chains={}",
                        inline_chains.len()
                    ),
                    RenderStep::Read3d {
                        volume, geometry, ..
                    } => {
                        format!("read3d {volume} {geometry}")
                    }
                    RenderStep::Write3d {
                        volume, geometry, ..
                    } => {
                        format!("write3d {volume} {geometry}")
                    }
                });
            }
        }
        spine
    }

    const SEARCH: &str = "search synth, synth3d, mixer, render\n";

    // `noise().noise3d(volumeSize: x16, _skip: true)` asks for the volume starter
    // to be skipped, so the chain keeps the 2-D image it already had.
    #[test]
    fn skipped_inline_3d_starter_keeps_the_prior_image() {
        let skipped = skipped_inline_starter_plan(
            &format!(
                "{SEARCH}noise().noise3d(volumeSize: x16, _skip: true).write(o0)\nrender(o0)\n"
            ),
            "skipped inline 3d starter",
        );
        let omitted = skipped_inline_starter_plan(
            &format!("{SEARCH}noise().write(o0)\nrender(o0)\n"),
            "omitted inline 3d starter",
        );
        let replaced = skipped_inline_starter_plan(
            &format!(
                "{SEARCH}noise().noise3d(volumeSize: x16, _skip: false).write(o0)\nrender(o0)\n"
            ),
            "live inline 3d starter",
        );
        let ordinary = skipped_inline_starter_plan(
            &format!("{SEARCH}noise().noise3d(volumeSize: x16).write(o0)\nrender(o0)\n"),
            "ordinary inline 3d starter",
        );
        assert!(skipped.diagnostics.is_empty(), "{:?}", skipped.diagnostics);
        assert_eq!(
            skipped_inline_starter_steps(&skipped),
            skipped_inline_starter_steps(&omitted),
            "_skip: true must leave the chain exactly as if the starter were omitted"
        );
        assert_eq!(
            skipped_inline_starter_steps(&replaced),
            skipped_inline_starter_steps(&ordinary),
            "_skip: false must compile as an ordinary replacement"
        );
        assert_ne!(
            skipped_inline_starter_steps(&skipped),
            skipped_inline_starter_steps(&replaced),
            "_skip: false must add the starter that _skip: true suppresses"
        );
    }

    // A skipped 2-D starter mid-chain (an image generated after a volume) must
    // not replace the live volume, and must carry no transition into render3d.
    #[test]
    fn skipped_inline_2d_starter_keeps_the_live_volume() {
        let skipped = skipped_inline_starter_plan(
            &format!(
                "{SEARCH}noise3d(volumeSize: x16).solid(_skip: true).render3d().write(o0)\nrender(o0)\n"
            ),
            "skipped inline 2d starter",
        );
        let omitted = skipped_inline_starter_plan(
            &format!("{SEARCH}noise3d(volumeSize: x16).render3d().write(o0)\nrender(o0)\n"),
            "omitted inline 2d starter",
        );
        let replaced = skipped_inline_starter_plan(
            &format!(
                "{SEARCH}noise3d(volumeSize: x16).solid(_skip: false).render3d().write(o0)\nrender(o0)\n"
            ),
            "live inline 2d starter",
        );
        assert!(skipped.diagnostics.is_empty(), "{:?}", skipped.diagnostics);
        assert_eq!(
            skipped_inline_starter_steps(&skipped),
            skipped_inline_starter_steps(&omitted),
            "_skip: true must leave the volume chain untouched"
        );
        assert_eq!(
            replaced
                .chains
                .iter()
                .flat_map(|chain| chain.steps.iter())
                .filter(|step| matches!(step, RenderStep::Effect { effect_id, .. } if effect_id == "synth/solid"))
                .count(),
            1,
            "_skip: false must keep the solid step"
        );
        assert_ne!(
            skipped_inline_starter_steps(&skipped),
            skipped_inline_starter_steps(&replaced),
            "_skip: false must add the starter that _skip: true suppresses"
        );
    }
}
