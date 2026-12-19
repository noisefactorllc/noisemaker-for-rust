use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as JsonValue;

use super::{
    DslArgument, DslBinding, DslCall, DslChain, DslChainElement, DslError, DslProgram,
    DslStatement, DslValue, Location, SurfaceRef, parse_dsl,
};
use crate::ParamValue;
use crate::automation::{AutomationField, AutomationValue};
use crate::catalog::{EffectCatalog, EffectDefinition, ParameterSpec, effect_catalog};
use crate::param::{resolve_string_choice, uses_authored_precision, validate_parameter_number};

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
        id: Option<String>,
        skip: bool,
        surface: String,
        loc: Location,
    },
    Effect {
        id: Option<String>,
        effect_id: String,
        params: BTreeMap<String, ParamValue>,
        surface_params: BTreeMap<String, SurfaceBinding>,
        explicit_params: Vec<String>,
        inline_chains: Vec<InlineChain>,
        loc: Location,
    },
    Write {
        id: Option<String>,
        surface: String,
        loc: Location,
    },
    // Built-in volume I/O (upstream `_write3d` and `_read3d`). write3d stores
    // the current volume and geometry under the two names and passes the chain
    // through; read3d starts a chain from them.
    Read3d {
        id: Option<String>,
        skip: bool,
        volume: String,
        geometry: String,
        loc: Location,
    },
    Write3d {
        id: Option<String>,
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

// One `elif` of a compiled branch.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledBranch {
    pub condition: DslValue,
    pub then: Vec<CompiledStatement>,
    pub loc: Location,
}

// A compiled program statement. An `if` compiles to a branch that holds its
// condition, its blocks and its `elif` branches. The plans keep their
// conditions and return values as written: the runtime does not execute
// control flow.
#[derive(Clone, Debug, PartialEq)]
pub enum CompiledStatement {
    Chain(CompiledChain),
    Branch {
        condition: DslValue,
        then: Vec<CompiledStatement>,
        elif: Vec<CompiledBranch>,
        otherwise: Vec<CompiledStatement>,
        loc: Location,
    },
    Return {
        value: Option<DslValue>,
        loc: Location,
    },
    Break {
        loc: Location,
    },
    Continue {
        loc: Location,
    },
}

impl CompiledStatement {
    // The steps of a chain statement; a control-flow statement holds none.
    #[must_use]
    pub fn steps(&self) -> &[RenderStep] {
        match self {
            CompiledStatement::Chain(chain) => &chain.steps,
            _ => &[],
        }
    }
}

// The control-flow keyword the runtime refuses a statement for.
#[must_use]
pub fn control_flow_keyword(statement: &CompiledStatement) -> Option<&'static str> {
    match statement {
        CompiledStatement::Chain(_) => None,
        CompiledStatement::Branch { .. } => Some("if"),
        CompiledStatement::Return { .. } => Some("return"),
        CompiledStatement::Break { .. } => Some("break"),
        CompiledStatement::Continue { .. } => Some("continue"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderPlan {
    pub search: Vec<String>,
    pub statements: Vec<CompiledStatement>,
    // The surface an explicit render() names. A program whose last statement
    // is control flow keeps no render surface and never reaches the runtime.
    pub render_surface: Option<String>,
    pub diagnostics: Vec<DslDiagnostic>,
    pub ast: DslProgram,
}

impl RenderPlan {
    // The chain statements, in source order. A plan that holds control flow
    // never reaches the renderer, so the chains a render runs are the plan's
    // chains.
    #[must_use]
    pub fn chains(&self) -> Vec<&CompiledChain> {
        self.statements
            .iter()
            .filter_map(|statement| match statement {
                CompiledStatement::Chain(chain) => Some(chain),
                _ => None,
            })
            .collect()
    }

    // The chain statement at an index among the plan's chains.
    #[must_use]
    pub fn chain(&self, index: usize) -> &CompiledChain {
        self.statements
            .iter()
            .filter_map(|statement| match statement {
                CompiledStatement::Chain(chain) => Some(chain),
                _ => None,
            })
            .nth(index)
            .expect("the plan holds a chain at this index")
    }
}

// The last surface a compiled statement writes, searching a branch's blocks
// too: the render surface defaults to it when no render() names one.
fn last_written_surface(statements: &[CompiledStatement]) -> Option<String> {
    fn visit(statements: &[CompiledStatement], last: &mut Option<String>) {
        for statement in statements {
            match statement {
                CompiledStatement::Branch {
                    then,
                    elif,
                    otherwise,
                    ..
                } => {
                    visit(then, last);
                    for branch in elif {
                        visit(&branch.then, last);
                    }
                    visit(otherwise, last);
                }
                _ => {
                    for step in statement.steps() {
                        if let RenderStep::Write { surface, .. } = step {
                            *last = Some(surface.clone());
                        }
                    }
                }
            }
        }
    }
    let mut last = None;
    visit(statements, &mut last);
    last
}

// One compiler warning the pinned authority reports on the compiled program
// (upstream pushDiag): an S002 out-of-range argument falls back to a default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DslDiagnostic {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
}

#[derive(Clone, Debug)]
enum Evaluated {
    // A `midi()`/`audio()` value call: unsupported in CPU ports, warned about
    // and ignored. Parameter consumers keep their declared default, matching
    // upstream's undefined-argument skip.
    Undefined,
    Number(f64),
    String(String),
    Bool(bool),
    Array(Vec<Evaluated>),
    Surface(SurfaceRef),
    Automation(AutomationValue),
    // Upstream's parser makes osc() an oscillator only when it has a `type:`
    // keyword, an oscKind member as its first positional, no arguments at all,
    // or keywords that are all oscillator fields. Any other osc() stays a call
    // to an effect named `osc`, which a parameter gives its default with S002,
    // without evaluating the call's arguments (upstream OSC_EFFECT_CALL).
    EffectCall,
}

#[derive(Clone, Debug)]
struct ResolvedArgument {
    name: Option<String>,
    value: Evaluated,
    loc: Location,
    // True when the value came from a string literal or a let bound to one.
    // A bare name on a string parameter with choices admits only a choice key.
    from_string: bool,
    from_enum_identifier: bool,
}

// One unbound identifier that survives declaration-time substitution, with
// the position its reference reports in a cycle error.
#[derive(Clone, Debug)]
struct UnboundRef {
    name: String,
    loc: Location,
}

// The per-argument unbound references of a partial. Named groups keep
// first-occurrence order and the last duplicate wins, as upstream's Map does.
#[derive(Clone, Debug, Default)]
struct PartialArgs {
    positional: Vec<Vec<UnboundRef>>,
    named: Vec<(String, Vec<UnboundRef>)>,
}

impl PartialArgs {
    fn set_named(&mut self, name: &str, group: Vec<UnboundRef>) {
        match self.named.iter_mut().find(|(existing, _)| existing == name) {
            Some(entry) => entry.1 = group,
            None => self.named.push((name.to_string(), group)),
        }
    }
}

// A `let` partial keeps its call unresolved. Its arguments resolve where it is
// called, as upstream's validator substitutes a symbol at each use.
#[derive(Clone, Debug)]
struct Partial {
    call: DslCall,
    color_splat_limit: Option<usize>,
    // The unbound references of each argument slot, recorded at declaration so
    // a later partial or call let can detect a cycle through this binding.
    partial_args: PartialArgs,
    unbound_refs: Vec<UnboundRef>,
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
        resolved: bool,
        value: Option<Evaluated>,
        // Whether the bound expression evaluates to a string literal or a let
        // bound to one; upstream's evaluateValue meta. A let whose value came
        // from a string literal, reached through a chain of lets, reports it
        // where an osc() type needs an enum member.
        from_string: bool,
        unbound_refs: Vec<UnboundRef>,
    },
    // Upstream `let x = noise` makes `x` an alias of the effect function, and
    // `let y = x` copies a partial or an alias.
    Alias(String),
    Partial(Partial),
}

// The registry-driven enum tables of one compile (upstream enumsFor): the
// static standard tables, the palette choices of filter/palette, and the
// choices of every registered effect parameter.
pub type RegisteredEnumTables =
    BTreeMap<String, BTreeMap<String, BTreeMap<String, BTreeMap<String, i64>>>>;

#[derive(Default)]
pub(crate) struct EnumTables {
    // [namespace][func][paramName] = choice name -> value.
    registered: RegisteredEnumTables,
    standard: BTreeMap<String, BTreeMap<String, i64>>,
}

// The `let` bindings of a program, plus the compiler of chain arguments.
struct CompileScope {
    catalog: &'static EffectCatalog,
    search: Vec<String>,
    bindings: BTreeMap<String, Binding>,
    // Chain arguments of the call whose arguments are resolving. `None` outside
    // chain compilation, where a chain is not a usable value.
    pending: Option<Vec<InlineChain>>,
    inline_count: usize,
    // Names of the program's lets that a later statement declares. Reading one
    // before its let reports S003, as upstream's validator does.
    pending_names: Option<BTreeSet<String>>,
    // Warnings the compile reports on the result, in argument-definition order
    // (upstream CompileScope.diagnostics).
    diagnostics: Vec<DslDiagnostic>,
    enums: EnumTables,
}

impl CompileScope {
    fn compile_inline_chain(&mut self, chain: &DslChain) -> Result<Evaluated, DslError> {
        let compiled = compile_chain(chain, self, true)?;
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

pub fn compile_dsl(source: &str, source_name: &str) -> Result<RenderPlan, DslError> {
    let ast = parse_dsl(source, source_name)?;
    let catalog = effect_catalog().map_err(|error| DslError::new(error.to_string(), &ast.loc))?;
    if ast.search.is_empty() {
        return Err(DslError::new("Missing required search directive", &ast.loc));
    }

    let mut scope = CompileScope {
        catalog,
        search: ast.search.clone(),
        bindings: BTreeMap::new(),
        pending: None,
        inline_count: 0,
        pending_names: None,
        diagnostics: Vec::new(),
        enums: enum_tables(catalog),
    };
    // Statement order (upstream 9cc041d0): a statement sees only the lets
    // declared at or before its own statement index; a later `let` of the same
    // name reassigns it for later statements; reading a pending name reports
    // S003.
    let mut next_binding = 0usize;
    let mut statements = Vec::new();
    for (statement_index, statement) in ast.statements.iter().enumerate() {
        declare_through(
            statement_index,
            &ast.bindings,
            &mut next_binding,
            &mut scope,
        )?;
        // pendingNames covers the whole statement compile, including inline
        // chains: every argument position reports a pending read, as upstream
        // does.
        scope.pending_names = Some(
            ast.bindings[next_binding..]
                .iter()
                .map(|binding| binding.name.clone())
                .collect(),
        );
        let compiled = compile_statement(statement, &mut scope);
        scope.pending_names = None;
        statements.push(compiled?);
    }
    declare_through(usize::MAX, &ast.bindings, &mut next_binding, &mut scope)?;
    let render_surface = ast
        .render
        .as_ref()
        .map(|surface| surface.name.clone())
        .or_else(|| last_written_surface(&statements));
    // Control flow reaches the expander's refusal even without an output.
    if render_surface.is_none()
        && !statements
            .iter()
            .any(|statement| control_flow_keyword(statement).is_some())
    {
        return Err(DslError::new(
            "No render surface specified and no write() found - add render(oN) or write(oN)",
            &ast.loc,
        ));
    }
    Ok(RenderPlan {
        search: ast.search.clone(),
        statements,
        render_surface,
        diagnostics: scope.diagnostics,
        ast,
    })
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

// Splits call arguments into positional and named slots. Named entries keep
// first-occurrence order and the last duplicate wins, as upstream's Map does.
fn call_args_by_slot(args: &[DslArgument]) -> (Vec<&DslArgument>, Vec<(String, &DslArgument)>) {
    let mut positional = Vec::new();
    let mut named: Vec<(String, &DslArgument)> = Vec::new();
    for arg in args {
        match &arg.name {
            None => positional.push(arg),
            Some(name) => match named.iter_mut().find(|(existing, _)| existing == name) {
                Some(entry) => entry.1 = arg,
                None => named.push((name.clone(), arg)),
            },
        }
    }
    (positional, named)
}

fn add_unique_ref(refs: &mut Vec<UnboundRef>, reference: UnboundRef) {
    if !refs.iter().any(|item| item.name == reference.name) {
        refs.push(reference);
    }
}

// Tracks the unbound identifiers that survive declaration-time substitution,
// mirroring upstream validator.js substitute(clone(v.expr), [v.name]) so
// partial and call lets refuse direct and indirect cycles at declaration time.
fn collect_unbound_refs(
    node: &DslValue,
    bindings: &BTreeMap<String, Binding>,
    resolving: &[String],
    throw_on_cycle: bool,
    out: &mut Vec<UnboundRef>,
) -> Result<(), DslError> {
    match node {
        DslValue::Identifier { name, loc } => {
            if resolving.iter().any(|item| item == name) {
                if throw_on_cycle {
                    let start = resolving.iter().position(|item| item == name).unwrap();
                    let mut cycle = resolving[start..].to_vec();
                    cycle.push(name.clone());
                    return Err(DslError {
                        code: Some("S001"),
                        ..DslError::new(
                            format!("Automation cycle detected: {}", cycle.join(" -> ")),
                            loc,
                        )
                    });
                }
                return Ok(());
            }
            let refs = match bindings.get(name) {
                Some(Binding::Value { unbound_refs, .. }) => unbound_refs,
                Some(Binding::Partial(partial)) => &partial.unbound_refs,
                // An effect alias contributes no references of its own.
                Some(Binding::Alias(_)) => return Ok(()),
                None => {
                    add_unique_ref(
                        out,
                        UnboundRef {
                            name: name.clone(),
                            loc: loc.clone(),
                        },
                    );
                    return Ok(());
                }
            };
            let mut next_resolving = resolving.to_vec();
            next_resolving.push(name.clone());
            for reference in refs {
                collect_unbound_refs(
                    &DslValue::Identifier {
                        name: reference.name.clone(),
                        loc: reference.loc.clone(),
                    },
                    bindings,
                    &next_resolving,
                    throw_on_cycle,
                    out,
                )?;
            }
            Ok(())
        }
        DslValue::Call(call) => {
            let (positional, named) = call_args_by_slot(&call.args);
            for arg in &positional {
                collect_unbound_refs(&arg.value, bindings, resolving, throw_on_cycle, out)?;
            }
            for (_, arg) in &named {
                collect_unbound_refs(&arg.value, bindings, resolving, throw_on_cycle, out)?;
            }
            Ok(())
        }
        DslValue::Chain(chain) => {
            for element in &chain.calls {
                if let DslChainElement::Call(call) = element {
                    collect_unbound_refs(
                        &DslValue::Call(Box::new(call.clone())),
                        bindings,
                        resolving,
                        throw_on_cycle,
                        out,
                    )?;
                }
            }
            Ok(())
        }
        DslValue::Vector { values, .. } => {
            for item in values {
                collect_unbound_refs(item, bindings, resolving, throw_on_cycle, out)?;
            }
            Ok(())
        }
        DslValue::Unary { argument, .. } => {
            collect_unbound_refs(argument, bindings, resolving, throw_on_cycle, out)
        }
        DslValue::Binary { left, right, .. } => {
            collect_unbound_refs(left, bindings, resolving, throw_on_cycle, out)?;
            collect_unbound_refs(right, bindings, resolving, throw_on_cycle, out)
        }
        // Scalars, array literals and surfaces contribute no references.
        _ => Ok(()),
    }
}

// Re-resolves one stored argument group against the current bindings, as the
// alias copy of a partial substitutes its references at declaration.
fn resolve_ref_group(
    group: &[UnboundRef],
    bindings: &BTreeMap<String, Binding>,
    resolving: &[String],
    out: &mut Vec<UnboundRef>,
) -> Result<(), DslError> {
    for reference in group {
        collect_unbound_refs(
            &DslValue::Identifier {
                name: reference.name.clone(),
                loc: reference.loc.clone(),
            },
            bindings,
            resolving,
            true,
            out,
        )?;
    }
    Ok(())
}

// The partial's references in argument order: positional groups, then named
// groups in insertion order, deduplicated by name (upstream addUniqueRef).
fn flatten_partial_refs(partial_args: &PartialArgs) -> Vec<UnboundRef> {
    let mut refs = Vec::new();
    for group in &partial_args.positional {
        for reference in group {
            add_unique_ref(&mut refs, reference.clone());
        }
    }
    for (_, group) in &partial_args.named {
        for reference in group {
            add_unique_ref(&mut refs, reference.clone());
        }
    }
    refs
}

// Declares one let. Statement order (upstream 9cc041d0): a chain sees only the
// lets declared at or before its own statement index; a later `let` of the same
// name reassigns it for later statements; reading a pending name reports S003.
// A bare identifier value must name something resolvable now (an earlier
// binding, an alias, or an effect), as upstream's declareVar requires.
fn declare_binding(binding: &DslBinding, scope: &mut CompileScope) -> Result<(), DslError> {
    if let DslValue::Call(call) = &binding.value {
        if !matches!(call.name.as_str(), "osc" | "midi" | "audio") {
            let resolving = std::slice::from_ref(&binding.name);
            let (positional, named) = call_args_by_slot(&call.args);
            let mut own_positional = Vec::new();
            let mut own_named: Vec<(String, Vec<UnboundRef>)> = Vec::new();
            for arg in &positional {
                let mut group = Vec::new();
                collect_unbound_refs(&arg.value, &scope.bindings, resolving, true, &mut group)?;
                own_positional.push(group);
            }
            for (name, arg) in &named {
                let mut group = Vec::new();
                collect_unbound_refs(&arg.value, &scope.bindings, resolving, true, &mut group)?;
                own_named.push((name.clone(), group));
            }
            // Other partial arguments keep their existing use-site resolution.
            let mut call = (**call).clone();
            capture_call_colors(&mut call, scope);
            let partial = match scope.bindings.get(&call.name) {
                Some(Binding::Partial(stored)) => {
                    let mut merged = merge_partial(stored, &call);
                    let mut partial_args = stored.partial_args.clone();
                    partial_args.positional.extend(own_positional);
                    for (name, group) in own_named {
                        partial_args.set_named(&name, group);
                    }
                    merged.partial_args = partial_args;
                    merged.unbound_refs = flatten_partial_refs(&merged.partial_args);
                    merged
                }
                previous => {
                    if let Some(Binding::Alias(name)) = previous {
                        call.name = name.clone();
                    }
                    let partial_args = PartialArgs {
                        positional: own_positional,
                        named: own_named,
                    };
                    let unbound_refs = flatten_partial_refs(&partial_args);
                    Partial {
                        call,
                        color_splat_limit: None,
                        partial_args,
                        unbound_refs,
                    }
                }
            };
            scope
                .bindings
                .insert(binding.name.clone(), Binding::Partial(partial));
            return Ok(());
        }
    }
    if let Some(alias) = alias_binding(&binding.value, scope) {
        if let Binding::Partial(stored) = &alias {
            // Copying a partial re-resolves its argument references against the
            // bindings declared since, so the copy cannot hide a cycle the
            // original recorded while a name was still unbound.
            let resolving = [
                binding.name.clone(),
                match &binding.value {
                    DslValue::Identifier { name, .. } => name.clone(),
                    _ => unreachable!("alias bindings come from identifier values"),
                },
            ];
            let mut partial_args = PartialArgs::default();
            for group in &stored.partial_args.positional {
                let mut resolved = Vec::new();
                resolve_ref_group(group, &scope.bindings, &resolving, &mut resolved)?;
                partial_args.positional.push(resolved);
            }
            for (name, group) in &stored.partial_args.named {
                let mut resolved = Vec::new();
                resolve_ref_group(group, &scope.bindings, &resolving, &mut resolved)?;
                partial_args.set_named(name, resolved);
            }
            let unbound_refs = flatten_partial_refs(&partial_args);
            scope.bindings.insert(
                binding.name.clone(),
                Binding::Partial(Partial {
                    call: stored.call.clone(),
                    color_splat_limit: stored.color_splat_limit,
                    partial_args,
                    unbound_refs,
                }),
            );
            return Ok(());
        }
        scope.bindings.insert(binding.name.clone(), alias);
        return Ok(());
    }
    if let DslValue::Identifier { name, loc } = &binding.value {
        let name = name.as_str();
        if !name.contains('.')
            && !scope.bindings.contains_key(name)
            && !resolvable_effect(scope, name)
        {
            let loc = loc.clone();
            return Err(DslError::new(
                format!("Variable used before assignment: '{name}'"),
                &loc,
            ));
        }
    }
    let mut unbound_refs = Vec::new();
    collect_unbound_refs(
        &binding.value,
        &scope.bindings,
        std::slice::from_ref(&binding.name),
        false,
        &mut unbound_refs,
    )?;
    let mut expr = binding.value.clone();
    capture_hex_colors(&mut expr, scope);
    scope.bindings.insert(
        binding.name.clone(),
        Binding::Value {
            expr,
            resolved: false,
            value: None,
            from_string: false,
            unbound_refs,
        },
    );
    Ok(())
}

// Upstream validator.js stateValues: names a condition reads from the runtime
// state when no let binds them.
const CONDITION_STATE_NAMES: [&str; 17] = [
    "time",
    "frame",
    "mouse",
    "resolution",
    "seed",
    "a",
    "u1",
    "u2",
    "u3",
    "u4",
    "s1",
    "s2",
    "b1",
    "b2",
    "a1",
    "a2",
    "deltaTime",
];

// Upstream resolveEnum for a condition's member path. A path headed by a value
// binding follows the binding's own expression.
fn resolve_condition_enum(
    segments: &[&str],
    scope: &CompileScope,
    seen: &BTreeSet<String>,
) -> Option<i64> {
    let (head, rest) = segments.split_first()?;
    if let Some(binding) = scope.bindings.get(*head) {
        // Upstream `if (scope.has(head))`: an alias or a partial head is not a
        // value binding, so its path does not resolve.
        let Binding::Value { expr, .. } = binding else {
            return None;
        };
        if seen.contains(*head) {
            return None;
        }
        let DslValue::Identifier { name, .. } = expr else {
            return None;
        };
        let mut next: Vec<&str> = name.split('.').collect();
        next.extend_from_slice(rest);
        let mut seen = seen.clone();
        seen.insert((*head).to_string());
        return resolve_condition_enum(&next, scope, &seen);
    }
    resolve_enum_path(segments, &scope.enums)
}

// Upstream reportReadsBeforeLet: a condition or return value that reads a name
// a later let declares reports S003.
fn check_pending_reads(value: &DslValue, scope: &CompileScope) -> Result<(), DslError> {
    fn visit(value: &DslValue, scope: &CompileScope) -> Result<(), DslError> {
        match value {
            DslValue::Identifier { name, loc } => {
                if !scope.bindings.contains_key(name)
                    && scope
                        .pending_names
                        .as_ref()
                        .is_some_and(|pending| pending.contains(name))
                {
                    return Err(DslError {
                        code: Some("S003"),
                        ..DslError::new(format!("Variable used before assignment: '{name}'"), loc)
                    });
                }
                Ok(())
            }
            DslValue::Array { values, .. } | DslValue::Vector { values, .. } => {
                for item in values {
                    visit(item, scope)?;
                }
                Ok(())
            }
            DslValue::Unary { argument, .. } => visit(argument, scope),
            DslValue::Binary { left, right, .. } => {
                visit(left, scope)?;
                visit(right, scope)
            }
            DslValue::Call(call) => visit_call(call, scope),
            DslValue::Chain(chain) => {
                for element in &chain.calls {
                    if let DslChainElement::Call(call) = element {
                        visit_call(call, scope)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    fn visit_call(call: &DslCall, scope: &CompileScope) -> Result<(), DslError> {
        for argument in &call.args {
            visit(&argument.value, scope)?;
        }
        Ok(())
    }
    if scope
        .pending_names
        .as_ref()
        .is_none_or(|pending| pending.is_empty())
    {
        return Ok(());
    }
    visit(value, scope)
}

// Upstream evalCondition's checks. A number, a boolean, a string, a chain or a
// call is a condition without a diagnostic. A bare name must be a let or a
// runtime state name (S003), and a member path must resolve as an enum (S001).
fn check_condition(
    value: &DslValue,
    scope: &CompileScope,
    seen: &mut BTreeSet<String>,
) -> Result<(), DslError> {
    let DslValue::Identifier { name, loc } = value else {
        return Ok(());
    };
    if name.contains('.') {
        let segments: Vec<&str> = name.split('.').collect();
        if resolve_condition_enum(&segments, scope, seen).is_none() {
            return Err(DslError {
                code: Some("S001"),
                ..DslError::new(format!("Unknown enum path: '{name}'"), loc)
            });
        }
        return Ok(());
    }
    if let Some(binding) = scope.bindings.get(name) {
        if !seen.insert(name.clone()) {
            return Ok(());
        }
        match binding {
            Binding::Alias(alias) => {
                let alias = DslValue::Identifier {
                    name: alias.clone(),
                    loc: loc.clone(),
                };
                check_condition(&alias, scope, seen)
            }
            Binding::Value { expr, .. } => check_condition(expr, scope, seen),
            Binding::Partial(_) => Ok(()),
        }
    } else if CONDITION_STATE_NAMES.contains(&name.as_str()) {
        Ok(())
    } else {
        Err(DslError {
            code: Some("S003"),
            ..DslError::new(format!("Variable used before assignment: '{name}'"), loc)
        })
    }
}

// Upstream compileBlock: a let inside a block applies to the rest of that block
// only, so a block cannot change how statements outside it compile.
fn compile_block(
    body: &[DslStatement],
    scope: &mut CompileScope,
) -> Result<Vec<CompiledStatement>, DslError> {
    let mut shadowed: Vec<(String, Option<Binding>)> = Vec::new();
    let mut result = Vec::new();
    for statement in body {
        if let DslStatement::Binding(binding) = statement {
            if !shadowed.iter().any(|(name, _)| *name == binding.name) {
                shadowed.push((
                    binding.name.clone(),
                    scope.bindings.get(&binding.name).cloned(),
                ));
            }
            declare_binding(binding, scope)?;
            continue;
        }
        result.push(compile_statement(statement, scope)?);
    }
    for (name, previous) in shadowed {
        match previous {
            Some(binding) => scope.bindings.insert(name, binding),
            None => scope.bindings.remove(&name),
        };
    }
    Ok(result)
}

// One branch of an `if`: its condition and its compiled block.
fn compile_branch(
    condition: &DslValue,
    body: &[DslStatement],
    scope: &mut CompileScope,
) -> Result<(DslValue, Vec<CompiledStatement>), DslError> {
    check_pending_reads(condition, scope)?;
    check_condition(condition, scope, &mut BTreeSet::new())?;
    Ok((condition.clone(), compile_block(body, scope)?))
}

// Upstream compileStmt for control flow. The plans keep their conditions and
// return values as written: the runtime does not execute control flow.
fn compile_statement(
    statement: &DslStatement,
    scope: &mut CompileScope,
) -> Result<CompiledStatement, DslError> {
    match statement {
        DslStatement::Chain(chain) => Ok(CompiledStatement::Chain(compile_chain(
            chain, scope, false,
        )?)),
        DslStatement::If(if_statement) => {
            let (condition, then) =
                compile_branch(&if_statement.condition, &if_statement.then, scope)?;
            let mut elif = Vec::new();
            for entry in &if_statement.elif {
                let (condition, then) = compile_branch(&entry.condition, &entry.then, scope)?;
                elif.push(CompiledBranch {
                    condition,
                    then,
                    loc: entry.loc.clone(),
                });
            }
            let otherwise = compile_block(if_statement.otherwise.as_deref().unwrap_or(&[]), scope)?;
            Ok(CompiledStatement::Branch {
                condition,
                then,
                elif,
                otherwise,
                loc: if_statement.loc.clone(),
            })
        }
        DslStatement::Return { value, loc } => {
            if let Some(value) = value {
                check_pending_reads(value, scope)?;
            }
            Ok(CompiledStatement::Return {
                value: value.clone(),
                loc: loc.clone(),
            })
        }
        DslStatement::Break { loc } => Ok(CompiledStatement::Break { loc: loc.clone() }),
        DslStatement::Continue { loc } => Ok(CompiledStatement::Continue { loc: loc.clone() }),
        // A let declares through the binding list, not as a statement; the
        // parser never places one in a program's statement list.
        DslStatement::Binding(binding) => unreachable!(
            "a top-level let declares through the binding list: {}",
            binding.name
        ),
    }
}

// Inspect a value alias without evaluating unused expressions or compiling chains.
fn bound_expression<'a>(mut value: &'a DslValue, scope: &'a CompileScope) -> &'a DslValue {
    let mut seen = BTreeSet::new();
    while let DslValue::Identifier { name, .. } = value {
        if !seen.insert(name) {
            break;
        }
        let Some(Binding::Value { expr, .. }) = scope.bindings.get(name) else {
            break;
        };
        value = expr;
    }
    value
}

fn capture_call_colors(call: &mut DslCall, scope: &CompileScope) {
    for arg in &mut call.args {
        capture_hex_colors(&mut arg.value, scope);
    }
}

// Only a hex colour is captured at declaration. Other values keep their
// use-site resolution, including values inside an inline effect chain.
fn capture_hex_colors(value: &mut DslValue, scope: &CompileScope) {
    match value {
        DslValue::Call(call) => capture_call_colors(call, scope),
        DslValue::Chain(chain) => {
            for element in &mut chain.calls {
                if let DslChainElement::Call(call) = element {
                    capture_call_colors(call, scope);
                }
            }
        }
        DslValue::Identifier { .. } => {
            let resolved = bound_expression(value, scope);
            if matches!(
                resolved,
                DslValue::Array {
                    hex_color: true,
                    ..
                }
            ) {
                *value = resolved.clone();
            }
        }
        _ => {}
    }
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

// Mirrors upstream shaders/src/renderer/canvas.js sanitizeEnumName.
fn sanitize_enum_name(name: &str) -> Option<String> {
    let mut result = String::new();
    let mut uppercase_next = false;
    for character in name.chars() {
        if character.is_whitespace() {
            uppercase_next = true;
        } else {
            result.push(if uppercase_next {
                uppercase_next = false;
                character.to_ascii_uppercase()
            } else {
                character
            });
        }
    }
    if result.is_empty()
        || !(result.chars().next().unwrap().is_ascii_alphabetic() || result.starts_with('_'))
        || result
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || character == '_'))
    {
        return None;
    }
    Some(result)
}

// Upstream resolveEnumPath over enumsFor's tables: a head in the registered
// namespace tables or the standard tables, then one member per further segment.
fn resolve_enum_path(segments: &[&str], enums: &EnumTables) -> Option<i64> {
    let (head, rest) = segments.split_first()?;
    let mut current = if let Some(registered) = enums.registered.get(*head) {
        serde_json::to_value(registered).ok()?
    } else {
        serde_json::to_value(enums.standard.get(*head)?).ok()?
    };
    for part in rest {
        current = current.get(part)?.clone();
    }
    current.as_i64()
}

// Mirrors upstream std_enums.js (palette entries come from the registry's
// filter/palette definition so they stay in lockstep with the catalog).
fn static_std_enums() -> BTreeMap<String, BTreeMap<String, i64>> {
    let table = |entries: &[(&str, i64)]| {
        entries
            .iter()
            .map(|(name, value)| (name.to_string(), *value))
            .collect::<BTreeMap<_, _>>()
    };
    [
        ("channel", table(&[("r", 0), ("g", 1), ("b", 2), ("a", 3)])),
        ("color", table(&[("mono", 0), ("rgb", 1), ("hsv", 2)])),
        (
            "oscType",
            table(&[
                ("sine", 0),
                ("linear", 1),
                ("sawtooth", 2),
                ("sawtoothInv", 3),
                ("square", 4),
                ("noise1d", 5),
                ("noise2d", 6),
            ]),
        ),
        (
            "oscKind",
            OSC_KIND_VALUES
                .iter()
                .map(|(value, name)| (name.to_string(), i64::from(*value)))
                .collect(),
        ),
        (
            "midiMode",
            table(&[
                ("noteChange", 0),
                ("gateNote", 1),
                ("gateVelocity", 2),
                ("triggerNote", 3),
                ("velocity", 4),
                ("cc", 5),
                ("cc14", 6),
                ("nrpn", 7),
                ("pitchBend", 8),
                ("pressure", 9),
                ("polyPressure", 10),
            ]),
        ),
        ("midiZone", table(&[("lower", 0), ("upper", 1)])),
        (
            "audioBand",
            table(&[("low", 0), ("mid", 1), ("high", 2), ("vol", 3), ("raw", 4)]),
        ),
    ]
    .into_iter()
    .map(|(name, entries)| (name.to_string(), entries))
    .collect()
}

// Mirrors upstream enumsFor: the standard tables plus a palette table from
// filter/palette's index choices, plus the choices of every registered effect
// parameter with sanitized aliases (skipping deprecated ':' names and nulls).
fn enum_tables(catalog: &EffectCatalog) -> EnumTables {
    let mut tables = EnumTables::default();
    if let Some(palette) = catalog
        .effects
        .get("filter/palette")
        .and_then(|definition| definition.params.get("index"))
        .and_then(|spec| spec.metadata.get("choices"))
        .and_then(serde_json::Value::as_object)
    {
        let mut palette_table = BTreeMap::new();
        for (name, value) in palette {
            if name.ends_with(':') {
                continue;
            }
            if let Some(value) = value.as_i64() {
                palette_table.insert(name.clone(), value);
            }
        }
        tables.standard.insert("palette".into(), palette_table);
    }
    for definition in catalog.effects.values() {
        for (param_name, spec) in &definition.params {
            if spec.metadata.contains_key("enum") || spec.metadata.contains_key("enumPath") {
                continue;
            }
            let Some(choices) = spec
                .metadata
                .get("choices")
                .and_then(serde_json::Value::as_object)
            else {
                continue;
            };
            let mut choice_table = BTreeMap::new();
            for (choice_name, value) in choices {
                if choice_name.ends_with(':') {
                    continue;
                }
                let Some(value) = value.as_i64() else {
                    continue;
                };
                choice_table.insert(choice_name.clone(), value);
                if let Some(sanitized) =
                    sanitize_enum_name(choice_name).filter(|sanitized| *sanitized != *choice_name)
                {
                    choice_table.insert(sanitized, value);
                }
            }
            tables
                .registered
                .entry(definition.namespace.clone())
                .or_default()
                .entry(definition.func.clone())
                .or_default()
                .insert(param_name.clone(), choice_table);
        }
    }
    tables.standard.extend(static_std_enums());
    tables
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
    // A subchain block contributes its body calls in place. Upstream's
    // validator wraps them in `_subchain_begin`/`_subchain_end` markers, which
    // its expander passes through without a render pass.
    let calls = chain
        .calls
        .iter()
        .flat_map(|element| match element {
            DslChainElement::Call(call) => vec![call.clone()],
            DslChainElement::Subchain(subchain) => subchain.body.clone(),
        })
        .collect::<Vec<_>>();
    for (index, source_call) in calls.iter().enumerate() {
        let mut call = source_call.clone();
        let mut color_splat_limit = None;
        let bound = scope.bindings.get(&call.name).cloned();
        match bound {
            Some(Binding::Alias(alias)) => call.name = alias,
            Some(Binding::Partial(partial)) => {
                let merged = merge_partial(&partial, &call);
                color_splat_limit = merged.color_splat_limit;
                call = merged.call;
            }
            Some(Binding::Value { .. }) => {
                // Upstream resolveCall leaves a call alone when the name's
                // symbol holds a value: the call resolves as an ordinary
                // effect call, and the value is substituted only in value
                // positions. A name no effect answers still refuses the call.
                let namespaces: Vec<String> = call
                    .namespace
                    .clone()
                    .map(|namespace| vec![namespace])
                    .unwrap_or_else(|| scope.search.clone());
                let resolves = namespaces.iter().any(|namespace| {
                    catalog
                        .effects
                        .contains_key(&format!("{namespace}/{}", call.name))
                });
                if !resolves {
                    return Err(DslError::new(
                        format!("Binding {:?} is not callable", call.name),
                        &call.loc,
                    ));
                }
            }
            None => {}
        }
        let mut id = None;
        let mut skip = false;
        let is_read = matches!(call.name.as_str(), "read" | "read3d");
        call.args.retain(|argument| match argument.name.as_deref() {
            Some("_id") => {
                id = match &argument.value {
                    DslValue::String(value) if valid_element_id(value) => Some(value.clone()),
                    _ => None,
                };
                false
            }
            Some("_skip") if is_read => {
                skip = matches!(argument.value, DslValue::Bool(true));
                false
            }
            Some("_skip") => !matches!(argument.value, DslValue::Bool(false)),
            _ => true,
        });
        let namespaces: Vec<String> = call
            .namespace
            .clone()
            .map(|namespace| vec![namespace])
            .unwrap_or_else(|| scope.search.clone());
        let effect_id = namespaces
            .iter()
            .map(|namespace| format!("{namespace}/{}", call.name))
            .find(|effect_id| catalog.effects.contains_key(effect_id.as_str()));
        let definition = effect_id.as_ref().map(|id| &catalog.effects[id]);
        if let Some(definition) = definition {
            call.args = effect_arguments(&call, definition, scope, color_splat_limit);
        }
        // Chain arguments compile while the arguments resolve; they belong to
        // this call.
        let outer_pending = scope.pending.take();
        scope.pending = Some(Vec::new());
        let resolved = resolve_args(&call, definition, scope);
        let inline_chains = scope.pending.take().unwrap_or_default();
        scope.pending = outer_pending;
        let args = resolved?;
        let call_loc = call.loc.clone();

        if call.name == "read" {
            let surface =
                one_surface_argument(&args, &call_loc, "read(surface) must begin a chain")?;
            if index != 0 {
                return Err(DslError::new("read(surface) must begin a chain", &call_loc));
            }
            steps.push(RenderStep::Read {
                id,
                skip,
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
            let surface =
                one_surface_argument(&args, &call_loc, "write(surface) requires a current image")?;
            if !has_image {
                return Err(DslError::new(
                    "write(surface) requires a current image",
                    &call_loc,
                ));
            }
            steps.push(RenderStep::Write {
                id,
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
            steps.push(RenderStep::Write3d {
                id,
                volume,
                geometry,
                loc: call_loc,
            });
            continue;
        }
        if index == 0 && call.name == "read3d" {
            if let Some((volume, geometry)) = read3d_references(&call) {
                steps.push(RenderStep::Read3d {
                    id,
                    skip,
                    volume,
                    geometry,
                    loc: call_loc,
                });
                has_volume = true;
                continue;
            }
        }

        let (effect_id, definition) = effect_id.zip(definition).ok_or_else(|| DslError {
            code: Some("S001"),
            ..DslError::new(
                format!(
                    "Unknown effect {:?} in search namespaces {}",
                    call.name,
                    namespaces.join(", ")
                ),
                &call_loc,
            )
        })?;
        match definition.domain.as_str() {
            "volume-generator" => {
                if index != 0 && !(definition.iterated && has_volume) {
                    return Err(DslError::new(
                        format!("Generator {effect_id} must begin a chain"),
                        &call_loc,
                    ));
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
            _ if definition.kind == "generator" => {
                if index != 0 {
                    return Err(DslError::new(
                        format!("Generator {effect_id} must begin a chain"),
                        &call_loc,
                    ));
                }
                starts_with_generator = true;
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
                has_image = true;
            }
            _ => {}
        }
        let normalized =
            normalize_arguments(&effect_id, definition, &args, &scope.bindings, &call_loc)?;
        steps.push(RenderStep::Effect {
            id,
            effect_id,
            params: normalized.params,
            surface_params: normalized.surface_params,
            explicit_params: normalized.explicit_params,
            inline_chains,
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
        && starts_with_generator
        && !matches!(
            steps.last(),
            Some(RenderStep::Write { .. }) | Some(RenderStep::Write3d { .. })
        )
    {
        return Err(DslError::new(
            "Generator chain must end with write(oN)",
            &chain.loc,
        ));
    }
    Ok(CompiledChain {
        steps,
        loc: chain.loc.clone(),
    })
}

fn valid_element_id(value: &str) -> bool {
    let mut chars = value.bytes();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn canonical_name<'a>(definition: &'a EffectDefinition, name: &'a str) -> &'a str {
    definition
        .param_aliases
        .as_ref()
        .and_then(|aliases| aliases.get(name))
        .map_or(name, String::as_str)
}

fn effect_arguments(
    call: &DslCall,
    definition: &EffectDefinition,
    scope: &CompileScope,
    color_splat_limit: Option<usize>,
) -> Vec<DslArgument> {
    let (mut positional, named): (Vec<_>, Vec<_>) = call
        .args
        .iter()
        .cloned()
        .partition(|arg| arg.name.is_none());
    let names = &definition.param_names;
    if call.arg_mode.as_deref() == Some("mixed") {
        // Keywords claim their own slots; positionals fill the remaining
        // unclaimed slots left to right (upstream effectArguments 'mixed').
        let mut named_by_canonical: BTreeMap<String, Vec<DslArgument>> = BTreeMap::new();
        let mut extra_named = Vec::new();
        let param_set: BTreeSet<&str> =
            BTreeSet::from_iter(definition.param_names.iter().map(String::as_str));
        for argument in named {
            let canonical = canonical_name(definition, argument.name.as_deref().unwrap_or(""));
            if !param_set.contains(canonical) {
                extra_named.push(argument);
                continue;
            }
            named_by_canonical
                .entry(canonical.to_string())
                .or_default()
                .push(argument);
        }
        let mut bound = Vec::new();
        let mut pos_cursor = 0usize;
        let mut splat_values: Option<[f64; 3]> = None;
        let mut splat_arg: Option<DslArgument> = None;
        for (index, param_name) in names.iter().enumerate() {
            let from_keyword = named_by_canonical.contains_key(param_name.as_str());
            if pos_cursor < positional.len()
                && param_name == "r"
                && definition.params["r"].parameter_type != "color"
                && names.get(index + 1).map(String::as_str) == Some("g")
                && names.get(index + 2).map(String::as_str) == Some("b")
            {
                if let DslValue::Array {
                    hex_color: true,
                    values,
                    ..
                } = bound_expression(&positional[pos_cursor].value, scope)
                {
                    let rgb = values
                        .iter()
                        .filter_map(|value| match value {
                            DslValue::Number(value) => Some(*value),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    if rgb.len() == values.len() {
                        splat_arg = Some(positional[pos_cursor].clone());
                        pos_cursor += 1;
                        splat_values = Some([
                            rgb.first().copied().unwrap_or_default(),
                            rgb.get(1).copied().unwrap_or_default(),
                            rgb.get(2).copied().unwrap_or_default(),
                        ]);
                    }
                }
            }
            if from_keyword {
                bound.extend(named_by_canonical.remove(param_name.as_str()).unwrap());
            } else if let (Some(splat_values), Some(splat_arg)) = (&splat_values, &splat_arg) {
                let value = match param_name.as_str() {
                    "r" => Some(splat_values[0]),
                    "g" => Some(splat_values[1]),
                    "b" => Some(splat_values[2]),
                    _ => None,
                };
                if let Some(value) = value {
                    bound.push(DslArgument {
                        name: Some(param_name.clone()),
                        value: DslValue::Number(value),
                        loc: splat_arg.loc.clone(),
                    });
                    continue;
                }
                if pos_cursor < positional.len() {
                    let mut argument = positional[pos_cursor].clone();
                    pos_cursor += 1;
                    argument.name = Some(param_name.clone());
                    bound.push(argument);
                }
            } else if pos_cursor < positional.len() {
                let mut argument = positional[pos_cursor].clone();
                pos_cursor += 1;
                argument.name = Some(param_name.clone());
                bound.push(argument);
            }
        }
        if pos_cursor < positional.len() {
            eprintln!(
                "Too many positional arguments for {0}(): '{0}' takes {1}",
                call.name,
                names.len()
            );
        }
        bound.extend(extra_named);
        return bound;
    }
    if positional.len() > names.len() {
        eprintln!(
            "Too many positional arguments for {0}(): '{0}' takes {1}",
            call.name,
            names.len()
        );
        positional.truncate(names.len());
    }
    if let Some(r) = names.iter().position(|name| name == "r") {
        if r < positional.len()
            && r < color_splat_limit.unwrap_or(usize::MAX)
            && definition.params["r"].parameter_type != "color"
            && names.get(r + 1).map(String::as_str) == Some("g")
            && names.get(r + 2).map(String::as_str) == Some("b")
        {
            let arg = &positional[r];
            if let DslValue::Array {
                hex_color: true,
                values,
                ..
            } = bound_expression(&arg.value, scope)
            {
                let rgb: Vec<_> = values
                    .iter()
                    .take(3)
                    .map(|value| DslArgument {
                        value: value.clone(),
                        ..arg.clone()
                    })
                    .collect();
                positional.splice(r..(r + 3).min(positional.len()), rgb);
            }
        }
    }
    if call.arg_mode.as_deref() == Some("merged") {
        // Drop overridden positionals before compiling inline chains or evaluating their values.
        let overridden: BTreeSet<_> = named
            .iter()
            .filter_map(|arg| arg.name.as_deref())
            .map(|name| canonical_name(definition, name))
            .collect();
        positional = positional
            .into_iter()
            .zip(names)
            .filter(|(_, name)| !overridden.contains(name.as_str()))
            .map(|(mut arg, name)| {
                arg.name = Some(name.clone());
                arg
            })
            .collect();
    }
    positional.extend(named);
    positional
}

// Parameter types whose value is a fixed-width vector. The pinned validator
// takes its own branch for each type: a constructor of the matching width
// supplies the components, a non-finite component reports S002 and the
// parameter takes its declared default, and any other form reports S002 and
// falls back as the branch describes.
fn vector_width(parameter_type: &str) -> Option<usize> {
    match parameter_type {
        "vec2" => Some(2),
        "vec3" => Some(3),
        "vec4" => Some(4),
        _ => None,
    }
}

fn is_vector_parameter(parameter_type: &str) -> bool {
    vector_width(parameter_type).is_some()
}

fn vector_fallback(param: Option<&ParameterSpec>, width: usize) -> Evaluated {
    match param.and_then(|param| json_default(&param.default)) {
        Some(Evaluated::Array(values))
            if values
                .iter()
                .all(|value| matches!(value, Evaluated::Number(_))) =>
        {
            Evaluated::Array(values)
        }
        _ => Evaluated::Array(
            (0..width)
                .map(|index| Evaluated::Number(if width == 4 && index == 3 { 1.0 } else { 0.0 }))
                .collect(),
        ),
    }
}

fn declared_default(param: &ParameterSpec) -> Evaluated {
    json_default(&param.default).unwrap_or(Evaluated::Undefined)
}

fn range_warning(scope: &mut CompileScope, name: &str, call: &str) {
    scope.diagnostics.push(DslDiagnostic {
        code: "S002",
        severity: "warning",
        message: format!("Argument out of range for '{name}' in {call}()"),
    });
}

fn finite_warning(scope: &mut CompileScope, name: &str, call: &str, value: f64) {
    scope.diagnostics.push(DslDiagnostic {
        code: "S002",
        severity: "warning",
        message: format!(
            "Argument out of range for '{name}' in {call}() (got {}, requires a finite number)",
            format_number(value)
        ),
    });
}

// The pinned validator's vector branches collect finite components and replace
// a non-number component with 0 (S002). When any component is non-finite the
// branch reports S002 and substitutes the declared default for the whole
// vector; it returns None here so the caller applies its own fallback.
// `array_element` selects the array-literal wording of the non-number warning.
fn check_vector_components(
    components: &[Evaluated],
    scope: &mut CompileScope,
    call: &str,
    name: &str,
    array_element: bool,
) -> Option<Evaluated> {
    let mut values = Vec::with_capacity(components.len());
    let mut non_finite = false;
    for component in components {
        match component {
            Evaluated::Number(number) => {
                if number.is_finite() {
                    values.push(Evaluated::Number(*number));
                } else {
                    finite_warning(scope, name, call, *number);
                    non_finite = true;
                }
            }
            _ => {
                if array_element {
                    scope.diagnostics.push(DslDiagnostic {
                        code: "S002",
                        severity: "warning",
                        message: format!("Array element must be a number for '{name}' in {call}()"),
                    });
                } else {
                    range_warning(scope, name, call);
                }
                values.push(Evaluated::Number(0.0));
            }
        }
    }
    if non_finite {
        return None;
    }
    Some(Evaluated::Array(values))
}

// A vector constructor's components without the generic vector check, which
// the pinned validator replaces with its per-type parameter branch.
fn vector_parameter_value(
    param: &ParameterSpec,
    node: &DslValue,
    scope: &mut CompileScope,
    call: &str,
    name: &str,
) -> Result<Evaluated, DslError> {
    let DslValue::Vector { width, values, .. } = node else {
        unreachable!("caller passes a vector node");
    };
    let declared_width = vector_width(&param.parameter_type).unwrap_or(*width);
    let components = values
        .iter()
        .map(|value| evaluate_value(value, scope, 0, &[], None))
        .collect::<Result<Vec<_>, _>>()?;
    let matches = if param.parameter_type == "color" {
        matches!(*width, 3 | 4) && components.len() == *width
    } else {
        *width == declared_width && components.len() == declared_width
    };
    if !matches {
        range_warning(scope, name, call);
        return Ok(if param.parameter_type == "color" {
            declared_default(param)
        } else {
            vector_fallback(Some(param), declared_width)
        });
    }
    match check_vector_components(&components, scope, call, name, false) {
        Some(value) => Ok(value),
        None if param.parameter_type == "color" => Ok(declared_default(param)),
        None => Ok(vector_fallback(Some(param), declared_width)),
    }
}

// Mirrors the pinned validator's per-parameter branches for vector, color and
// numeric parameters: a division by zero result reports S002 and the parameter
// takes its default instead of leaking a non-finite value into a step.
#[allow(clippy::too_many_arguments)]
fn parameter_contract(
    param: &ParameterSpec,
    node: Option<&DslValue>,
    resolved: Evaluated,
    scope: &mut CompileScope,
    call: &str,
    name: &str,
    argument_loc: &Location,
    resolved_by_name: &BTreeMap<String, Evaluated>,
    aliases: Option<&BTreeMap<String, String>>,
) -> Result<Evaluated, DslError> {
    let parameter_type = param.parameter_type.as_str();
    if parameter_type == "surface" {
        return Ok(resolved);
    }
    // An array literal takes its own branch before the per-type branches: an
    // element that is not a number becomes 0 with S002, and a non-finite
    // element replaces the whole value with the declared default.
    if let Some(DslValue::Array {
        hex_color: false,
        values,
        ..
    }) = node
    {
        let components = values
            .iter()
            .map(|value| evaluate_value(value, scope, 0, &[], None))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(
            match check_vector_components(&components, scope, call, name, true) {
                Some(value) => value,
                None => declared_default(param),
            },
        );
    }
    if matches!(parameter_type, "float" | "int") {
        // A vector constructor, array or hex color is not a number: the
        // reference numeric branch reports S002 and keeps the declared default.
        if matches!(resolved, Evaluated::Array(_)) {
            range_warning(scope, name, call);
            return Ok(declared_default(param));
        }
        if let Evaluated::Number(number) = resolved {
            if !number.is_finite() {
                finite_warning(scope, name, call, number);
                // The reference reads a `defaultFrom` sibling's own resolved
                // value first, then the declared default.
                if let Some(source) = param
                    .metadata
                    .get("defaultFrom")
                    .and_then(JsonValue::as_str)
                {
                    let referenced = aliases
                        .and_then(|aliases| aliases.get(source))
                        .map_or(source, String::as_str);
                    if let Some(value) = resolved_by_name.get(referenced) {
                        return Ok(value.clone());
                    }
                }
                return Ok(declared_default(param));
            }
        }
        return Ok(resolved);
    }
    let width = vector_width(parameter_type);
    if width.is_none() && parameter_type != "color" {
        return Ok(resolved);
    }
    let width = width.unwrap_or(3);
    match node {
        // A quoted string literal is S001 on every vector and color parameter.
        Some(DslValue::String(_)) => Err(DslError {
            code: Some("S001"),
            ..DslError::new(
                format!("String literal not allowed for {parameter_type} parameter '{name}'"),
                argument_loc,
            )
        }),
        Some(vector @ DslValue::Vector { .. }) => {
            vector_parameter_value(param, vector, scope, call, name)
        }
        // A hex color on a vector parameter always carries its alpha
        // component upstream: vec3 takes the first three, vec4 keeps all
        // four, and vec2 reports S002 and takes the default.
        Some(DslValue::Array {
            hex_color: true, ..
        }) => {
            if parameter_type == "color" {
                return Ok(resolved);
            }
            if parameter_type == "vec2" {
                range_warning(scope, name, call);
                return Ok(vector_fallback(Some(param), width));
            }
            let Evaluated::Array(mut components) = resolved else {
                return Ok(resolved);
            };
            if components.len() == 3 {
                components.push(Evaluated::Number(1.0));
            }
            if parameter_type == "vec3" {
                components.truncate(3);
            }
            Ok(Evaluated::Array(components))
        }
        Some(DslValue::Identifier {
            name: identifier,
            loc,
        }) if matches!(resolved, Evaluated::String(_)) => {
            // A bound name was substituted by its value; the reference reads
            // the value's own node type, so a let-bound string is S001.
            if scope.bindings.contains_key(identifier) {
                return Err(DslError {
                    code: Some("S001"),
                    ..DslError::new(
                        format!(
                            "String literal not allowed for {parameter_type} parameter '{name}'"
                        ),
                        loc,
                    )
                });
            }
            let Evaluated::String(state) = resolved else {
                unreachable!("the guard requires a string");
            };
            if parameter_type == "vec2" {
                if !CONDITION_STATE_NAMES.contains(&state.as_str()) {
                    return Err(DslError {
                        code: Some("S003"),
                        ..DslError::new(format!("Variable used before assignment: '{state}'"), loc)
                    });
                }
                // A state name is an Ident the vec2 branch does not accept.
                range_warning(scope, name, call);
                return Ok(vector_fallback(Some(param), width));
            }
            Ok(if parameter_type == "color" {
                declared_default(param)
            } else {
                vector_fallback(Some(param), width)
            })
        }
        _ => {
            if matches!(resolved, Evaluated::Array(_)) {
                return Ok(resolved);
            }
            if parameter_type == "color" {
                if node.is_some() {
                    range_warning(scope, name, call);
                }
                return Ok(declared_default(param));
            }
            if node.is_some() {
                range_warning(scope, name, call);
            }
            Ok(vector_fallback(Some(param), width))
        }
    }
}

fn resolve_args(
    call: &DslCall,
    definition: Option<&EffectDefinition>,
    scope: &mut CompileScope,
) -> Result<Vec<ResolvedArgument>, DslError> {
    // Positionals fill definition slots left to right; a nameless argument
    // consumes a slot only when a definition is known (upstream
    // `arg.name ?? definition?.paramNames[positional++]`).
    let mut positional = 0usize;
    let mut diagnostic_groups: Vec<(i64, Vec<DslDiagnostic>)> = Vec::new();
    let mut resolved_args = Vec::new();
    // The parameters resolved so far, keyed by canonical name: a numeric
    // `defaultFrom` reads its sibling's own resolved value first.
    let mut resolved_by_name: BTreeMap<String, Evaluated> = BTreeMap::new();
    for argument in &call.args {
        let diagnostic_start = scope.diagnostics.len();
        let written = argument.name.clone().or_else(|| {
            let definition = definition?;
            let name = definition.param_names.get(positional)?;
            Some(name.clone())
        });
        if definition.is_some() && argument.name.is_none() {
            positional += 1;
        }
        let name = definition.and_then(|definition| {
            written
                .as_ref()
                .map(|written| canonical_name(definition, written).to_string())
        });
        if definition.is_some() {
            if let DslValue::Chain(chain) = bound_expression(&argument.value, scope) {
                if chain.calls.iter().any(|element| {
                    !matches!(element,
                    DslChainElement::Call(call) if !matches!(call.name.as_str(), "read" | "read3d"))
                }) {
                    let name = name.clone().unwrap_or_else(|| "undefined".to_string());
                    return Err(DslError {
                        code: Some("S001"),
                        ..DslError::new(
                            format!(
                                "Chain for argument '{name}' in {}() may contain only effect calls",
                                call.name
                            ),
                            &chain.loc,
                        )
                    });
                }
            }
        }
        let mut from_string = false;
        let from_enum_identifier = matches!(
            &argument.value,
            DslValue::Identifier { name, .. } if !scope.bindings.contains_key(name)
        );
        // A vector constructor bound to the parameter type takes the vector
        // branch directly, so a `let` that names a constructor is read as the
        // constructor it binds.
        let vector_node = match (definition, name.as_ref()) {
            (Some(definition), Some(name))
                if definition
                    .params
                    .get(name.as_str())
                    .is_some_and(|param| is_vector_parameter(&param.parameter_type)) =>
            {
                match bound_expression(&argument.value, scope) {
                    vector @ DslValue::Vector { .. } => Some((vector.clone(), name.clone())),
                    _ => None,
                }
            }
            _ => None,
        };
        let mut value = if let Some((vector, name)) = &vector_node {
            from_string = false;
            let param = &definition.expect("a vector node needs a definition").params[name];
            vector_parameter_value(param, vector, scope, &call.name, name)?
        } else {
            let value = evaluate_value(&argument.value, scope, 0, &[], Some(&mut from_string))?;
            resolve_argument_value(&argument.value, scope, value)
        };
        if vector_node.is_none() {
            if let (Some(definition), Some(name)) = (definition, &name) {
                if let Some(param) = definition.params.get(name.as_str()) {
                    value = parameter_contract(
                        param,
                        Some(&argument.value),
                        value,
                        scope,
                        &call.name,
                        name,
                        &argument.loc,
                        &resolved_by_name,
                        definition.param_aliases.as_ref(),
                    )?;
                }
            }
        }
        if let (Some(name), false) = (&name, matches!(value, Evaluated::Undefined)) {
            resolved_by_name.insert(name.clone(), value.clone());
        }
        if let Evaluated::EffectCall = value {
            if let (Some(definition), Some(name)) = (definition, &name) {
                let param = definition.params.get(name.as_str());
                if let Some(param) = param {
                    match param.parameter_type.as_str() {
                        "string" => {
                            return Err(DslError {
                                code: Some("S001"),
                                ..DslError::new(
                                    format!(
                                        "String parameter '{name}' requires a quoted string literal, got Call"
                                    ),
                                    value_or_call_loc(Some(&&argument.value), &argument.loc),
                                )
                            });
                        }
                        "bool" | "boolean" => {
                            scope.diagnostics.push(DslDiagnostic {
                                code: "S002",
                                severity: "warning",
                                message: format!(
                                    "Argument out of range for '{name}' in {}()",
                                    call.name
                                ),
                            });
                            value = match json_default(&param.default) {
                                Some(Evaluated::Bool(value)) => Evaluated::Bool(value),
                                Some(Evaluated::Number(value)) => Evaluated::Bool(value != 0.0),
                                _ => Evaluated::Bool(false),
                            };
                        }
                        "member" | "enum" => {
                            if let Some(default) = json_default(&param.default) {
                                value = default;
                            }
                        }
                        "float" | "int" | "palette" | "color" | "vec4" | "vec3" | "vec2"
                        | "mat3"
                            if !param.default.is_null() =>
                        {
                            scope.diagnostics.push(DslDiagnostic {
                                code: "S002",
                                severity: "warning",
                                message: format!(
                                    "Argument out of range for '{name}' in {}()",
                                    call.name
                                ),
                            });
                            if let Some(default) = json_default(&param.default) {
                                value = default;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let group_index = definition
            .and_then(|definition| {
                name.as_ref().map(|name| {
                    definition
                        .param_names
                        .iter()
                        .position(|param| param == name)
                        .map_or(-1, |index| index as i64)
                })
            })
            .unwrap_or(0);
        diagnostic_groups.push((group_index, scope.diagnostics.split_off(diagnostic_start)));
        resolved_args.push(ResolvedArgument {
            name: argument.name.clone(),
            value,
            loc: argument.loc.clone(),
            from_string,
            from_enum_identifier,
        });
    }
    diagnostic_groups.sort_by_key(|(index, _)| *index);
    for (_, entries) in diagnostic_groups {
        scope.diagnostics.extend(entries);
    }
    Ok(resolved_args)
}

// Mirrors upstream's resolveArgValue: a let-bound numeric argument is cloned
// with a structural copy, and the structural copy of a number is the number
// itself, so a let-bound -0, NaN or infinity keeps its exact value. A direct
// argument keeps Infinity, -Infinity, NaN and -0 in the same way.
fn resolve_argument_value(_node: &DslValue, _scope: &CompileScope, value: Evaluated) -> Evaluated {
    value
}

// `resolving` threads the chain of binding names currently being resolved so a
// cyclic let set (`let a = b`, `let b = a`) fails instead of looping forever,
// as upstream's validator substitution detects the same cycle. `osc_depth` is
// the automation nesting depth: only oscillator fields deepen it. `from_string`
// reports whether the value came from a string literal or a let bound to one;
// nested components, arithmetic operands and chains never propagate it.
fn evaluate_value(
    value: &DslValue,
    scope: &mut CompileScope,
    osc_depth: usize,
    resolving: &[String],
    mut from_string: Option<&mut bool>,
) -> Result<Evaluated, DslError> {
    match value {
        DslValue::Number(value) => Ok(Evaluated::Number(*value)),
        DslValue::String(value) => {
            if let Some(flag) = from_string.as_deref_mut() {
                *flag = true;
            }
            Ok(Evaluated::String(value.clone()))
        }
        DslValue::Bool(value) => Ok(Evaluated::Bool(*value)),
        DslValue::Surface(surface) => Ok(Evaluated::Surface(surface.clone())),
        DslValue::Array { values, .. } => values
            .iter()
            .map(|value| evaluate_value(value, scope, osc_depth, resolving, None))
            .collect::<Result<Vec<_>, _>>()
            .map(Evaluated::Array),
        DslValue::Identifier { name, loc } => match scope.bindings.get(name) {
            Some(Binding::Value {
                resolved,
                value: bound,
                from_string: literal,
                ..
            }) if *resolved => {
                if let Some(flag) = from_string {
                    *flag |= *literal;
                }
                Ok(bound.clone().expect("resolved bindings hold a value"))
            }
            Some(Binding::Partial(_)) => Err(DslError::new(
                format!("Effect partial {name:?} cannot be used as a value"),
                loc,
            )),
            // An effect alias used as a value stays the effect's bare name.
            Some(Binding::Alias(alias)) => Ok(Evaluated::String(alias.clone())),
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
                let expr = match scope.bindings.get(name) {
                    Some(Binding::Value { expr, .. }) => expr.clone(),
                    _ => unreachable!("only value bindings reach lazy resolution"),
                };
                let mut next_resolving = resolving.to_vec();
                next_resolving.push(name.clone());
                let mut binding_from_string = false;
                let value = evaluate_value(
                    &expr,
                    scope,
                    osc_depth,
                    &next_resolving,
                    Some(&mut binding_from_string),
                )?;
                if let Some(Binding::Value {
                    resolved,
                    value: bound,
                    from_string: literal,
                    ..
                }) = scope.bindings.get_mut(name)
                {
                    *resolved = true;
                    *bound = Some(value.clone());
                    *literal = binding_from_string;
                }
                if let Some(flag) = from_string {
                    *flag |= binding_from_string;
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
                        format!("Variable used before assignment: '{name}'"),
                        loc,
                    ));
                }
                Ok(Evaluated::String(name.clone()))
            }
        },
        // Components keep their evaluated form; the parameter contract reports a
        // non-number component (S002, replaced by 0) as upstream's vector
        // branches do.
        DslValue::Vector { values, .. } => values
            .iter()
            .map(|value| evaluate_value(value, scope, 0, resolving, None))
            .collect::<Result<Vec<_>, _>>()
            .map(Evaluated::Array),
        DslValue::Unary {
            operator,
            argument,
            loc,
        } => {
            let Evaluated::Number(value) = evaluate_value(argument, scope, 0, resolving, None)?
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
                evaluate_value(left, scope, 0, resolving, None)?,
                evaluate_value(right, scope, 0, resolving, None)?,
            ) else {
                return Err(DslError::new("Arithmetic requires numeric values", loc));
            };
            Ok(Evaluated::Number(match operator.as_str() {
                "+" => left + right,
                "-" => left - right,
                "*" => left * right,
                _ => left / right,
            }))
        }
        // Upstream parses `osc(...)`, `midi(...)` and `audio(...)` as automation
        // value calls. The CPU port has no live MIDI or audio input, so midi()
        // and audio() warn and leave their consumers' offline defaults in
        // place. An osc() that the parser does not make an oscillator stays a
        // call to an effect named `osc`: the consumer parameter gives it its
        // default with S002, and its arguments are never evaluated.
        DslValue::Call(call) if call.name == "osc" && !is_oscillator_call(call) => {
            Ok(Evaluated::EffectCall)
        }
        DslValue::Call(call) if matches!(call.name.as_str(), "osc" | "midi" | "audio") => {
            compile_automation_call(call, scope, osc_depth, resolving)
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

fn merge_partial(stored: &Partial, call: &DslCall) -> Partial {
    let previous = &stored.call;
    let mut merged = call.clone();
    merged.name = previous.name.clone();
    merged.namespace = call
        .namespace
        .clone()
        .or_else(|| previous.namespace.clone());
    let mut color_splat_limit = stored.color_splat_limit;
    if call.arg_mode.is_none() {
        merged.args = previous.args.clone();
        merged.arg_mode = previous.arg_mode.clone();
    } else if previous.arg_mode.is_some() {
        let (mut positional, mut named) = (Vec::new(), Vec::<DslArgument>::new());
        for arg in previous.args.iter().chain(&call.args) {
            if arg.name.is_none() {
                positional.push(arg.clone());
            } else if let Some(existing) = named.iter_mut().find(|other| other.name == arg.name) {
                *existing = arg.clone();
            } else {
                named.push(arg.clone());
            }
        }
        let written_mixed = previous.arg_mode.as_deref() == Some("mixed")
            || call.arg_mode.as_deref() == Some("mixed");
        merged.arg_mode = Some(
            if positional.is_empty() {
                "named"
            } else if written_mixed {
                "mixed"
            } else if named.is_empty() {
                "positional"
            } else {
                "merged"
            }
            .into(),
        );
        if !written_mixed
            && !positional.is_empty()
            && previous
                .args
                .iter()
                .any(|arg| !matches!(arg.name.as_deref(), None | Some("_id" | "_skip")))
        {
            color_splat_limit.get_or_insert_with(|| {
                previous
                    .args
                    .iter()
                    .filter(|arg| arg.name.is_none())
                    .count()
            });
        }
        positional.extend(named);
        merged.args = positional;
    }
    Partial {
        call: merged,
        color_splat_limit,
        partial_args: PartialArgs::default(),
        unbound_refs: Vec::new(),
    }
}

// `read3d(vol, geo)` and `write3d(vol, geo)` take two positional references:
// identifiers such as vol0 and geo0, or surface references (upstream
// parseWriteCall and the validator's Read3D handling).
fn volume_references(call: &DslCall) -> Option<(String, String)> {
    if call.arg_mode.as_deref() != Some("positional") || call.args.len() != 2 {
        return None;
    }
    let mut names = Vec::new();
    for argument in &call.args {
        match &argument.value {
            DslValue::Surface(surface) => names.push(surface.name.clone()),
            DslValue::Identifier { name, .. } if !name.contains('.') => names.push(name.clone()),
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
        let tex3d = named.get("tex3d")?.clone();
        let geo = named.get("geo")?.clone();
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

fn members_root_shadowed_by_value(bindings: &BTreeMap<String, Binding>, root: &str) -> bool {
    matches!(bindings.get(root), Some(Binding::Value { .. }))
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

fn normalize_arguments(
    effect_id: &str,
    definition: &EffectDefinition,
    args: &[ResolvedArgument],
    bindings: &BTreeMap<String, Binding>,
    loc: &Location,
) -> Result<NormalizedArguments, DslError> {
    let mut params = BTreeMap::new();
    let mut surface_params = BTreeMap::new();
    for name in &definition.param_names {
        let spec = &definition.params[name];
        if member_enum_root(spec).is_some_and(|root| members_root_shadowed_by_value(bindings, root))
        {
            apply_parameter(
                name,
                spec,
                Evaluated::Number(0.0),
                &mut params,
                &mut surface_params,
                loc,
                uses_authored_precision(definition),
                false,
                false,
            )?;
            continue;
        }
        if let Some(value) = json_default(&spec.default) {
            apply_parameter(
                name,
                spec,
                value,
                &mut params,
                &mut surface_params,
                loc,
                uses_authored_precision(definition),
                false,
                true,
            )?;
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
                eprintln!(
                    "param '{}' is deprecated, use '{}' instead. Aliases will be removed on 2027-06-01.",
                    supplied, name
                );
            }
        }
        // A midi()/audio() value is undefined in CPU ports: skip it so the
        // parameter keeps its declared default, as upstream's parameter loop
        // skips undefined arguments.
        if matches!(argument.value, Evaluated::Undefined) {
            continue;
        }
        // The first spelling of a parameter fixes its explicit-parameter
        // index, even if the canonical spelling supplies its final value.
        if explicit_seen.insert(name.clone()) {
            explicit_params.push(name.clone());
        }
        if supplied_name != Some(name.clone()) && canonical_supplied.contains(&name) {
            continue;
        }
        let spec = &definition.params[&name];
        let mut value = argument.value.clone();
        if argument.from_enum_identifier
            && member_enum_root(spec)
                .is_some_and(|root| members_root_shadowed_by_value(bindings, root))
        {
            if let Evaluated::String(ref text) = value {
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
        apply_parameter(
            &name,
            spec,
            value,
            &mut params,
            &mut surface_params,
            &argument.loc,
            uses_authored_precision(definition),
            argument.from_string,
            false,
        )?;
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

fn json_default(value: &JsonValue) -> Option<Evaluated> {
    match value {
        JsonValue::Null => None,
        JsonValue::Bool(value) => Some(Evaluated::Bool(*value)),
        JsonValue::Number(value) => value.as_f64().map(Evaluated::Number),
        JsonValue::String(value) => Some(Evaluated::String(value.clone())),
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
    let Evaluated::String(text) = &value else {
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

#[allow(clippy::too_many_arguments)]
fn apply_parameter(
    name: &str,
    spec: &ParameterSpec,
    value: Evaluated,
    params: &mut BTreeMap<String, ParamValue>,
    surfaces: &mut BTreeMap<String, SurfaceBinding>,
    loc: &Location,
    keep_precision: bool,
    from_string: bool,
    is_default: bool,
) -> Result<(), DslError> {
    let fail = |message: String| DslError::new(format!("Parameter {name:?} {message}"), loc);
    // An array literal may supply any parameter: the reference's array-literal
    // branch precedes the per-type branches and the compile path has already
    // checked its elements, so it passes through as an array.
    if let Evaluated::Array(values) = &value {
        let components = values
            .iter()
            .map(|value| match value {
                Evaluated::Number(value) if value.is_finite() => Ok(*value),
                _ => Err(fail(format!("must be a {}", spec.parameter_type))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        params.insert(name.into(), ParamValue::vector(components, keep_precision));
        return Ok(());
    }
    // An `osc(...)` automation value (numeric params only, matching upstream's
    // uniformSpecs contract) is kept as-is here and resolved to a concrete
    // number per render in the renderer; static values validate as before.
    if let Evaluated::Automation(descriptor) = &value {
        if matches!(spec.parameter_type.as_str(), "float" | "int") {
            params.insert(name.into(), ParamValue::Automation(descriptor.clone()));
            return Ok(());
        }
    }
    // A quoted string literal, directly or through a let binding, is valid only
    // on a `string` parameter. The pinned validator rejects it on every other
    // typed parameter; a declared default is never a quoted literal, so it
    // passes here.
    if from_string && !is_default {
        let rejection = match spec.parameter_type.as_str() {
            "int" | "float" => Some(format!(
                "String literal not allowed for numeric parameter '{name}' - strings are only valid for type: \"string\" parameters"
            )),
            "member" | "enum" => Some(format!(
                "String literal not allowed for member/enum parameter '{name}'"
            )),
            "palette" => Some(format!(
                "String literal not allowed for palette parameter '{name}'"
            )),
            "color" => Some(format!(
                "String literal not allowed for color parameter '{name}'"
            )),
            "surface" => Some(format!(
                "String literal not allowed for surface parameter '{name}'"
            )),
            "volume" => Some(format!(
                "String literal not allowed for volume parameter '{name}'"
            )),
            "geometry" => Some(format!(
                "String literal not allowed for geometry parameter '{name}'"
            )),
            _ => None,
        };
        if let Some(message) = rejection {
            return Err(DslError {
                code: Some("S001"),
                ..DslError::new(message, loc)
            });
        }
    }
    match spec.parameter_type.as_str() {
        "surface" => match value {
            Evaluated::String(value) if value == "none" => {
                surfaces.remove(name);
            }
            Evaluated::String(value) if value == "inputTex" => {
                surfaces.insert(name.into(), SurfaceBinding::Current);
            }
            Evaluated::Surface(surface) => {
                surfaces.insert(name.into(), SurfaceBinding::Surface(surface.name));
            }
            _ => return Err(fail("must be a surface reference".into())),
        },
        "float" => {
            let value = float_choice_value(name, spec, value, loc)?;
            let Evaluated::Number(value) = value else {
                return Err(fail("must be a finite number".into()));
            };
            validate_parameter_number(name, spec, value, false)
                .map_err(|message| DslError::new(message, loc))?;
            if !(value as f32).is_finite() {
                return Err(fail("must be representable as a finite f32 number".into()));
            }
            params.insert(name.into(), ParamValue::number(value, keep_precision));
        }
        "int" | "enum" | "member" | "palette" => {
            // A member/palette parameter passes a direct non-finite Number
            // through enum validation, as the pinned reference compiler does;
            // every other type keeps strict integer validation.
            match (&value, spec.parameter_type.as_str()) {
                (Evaluated::Number(number), "member" | "palette") if !number.is_finite() => {
                    params.insert(name.into(), ParamValue::NonFinite(*number));
                    return Ok(());
                }
                _ => {}
            }
            let negative_zero = parameter_keeps_negative_zero(spec, &value);
            let integer = enum_or_integer(name, spec, value, loc)?;
            validate_parameter_number(name, spec, f64::from(integer), true)
                .map_err(|message| DslError::new(message, loc))?;
            params.insert(
                name.into(),
                if negative_zero {
                    ParamValue::Float(-0.0)
                } else {
                    ParamValue::Int(integer)
                },
            );
        }
        "bool" | "boolean" => {
            // The DSL compiler lets a Number argument (non-finite included)
            // reach bool validation: any Number with value !== 0 coerces true,
            // as the pinned reference compiler does. Non-numeric values keep
            // strict validation.
            let boolean = match value {
                Evaluated::Bool(value) => value,
                Evaluated::Number(value) => value != 0.0,
                _ => return Err(fail("must be boolean".into())),
            };
            params.insert(name.into(), ParamValue::Bool(boolean));
        }
        "color" | "vec2" | "vec3" | "vec4" | "mat3" => {
            let value = match value {
                Evaluated::String(value)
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
            let Evaluated::Array(values) = value else {
                return Err(fail(format!("must be a {}", spec.parameter_type)));
            };
            let components = values
                .into_iter()
                .map(|value| match value {
                    Evaluated::Number(value) if value.is_finite() => {
                        if (value as f32).is_finite() {
                            Ok(value)
                        } else {
                            Err(fail(format!(
                                "must be representable as a finite {}",
                                spec.parameter_type
                            )))
                        }
                    }
                    _ => Err(fail(format!("must be a {}", spec.parameter_type))),
                })
                .collect::<Result<Vec<_>, _>>()?;
            // The contract already reported a non-number or non-finite
            // component; an array literal keeps its own length and the
            // runtime gives a vector its declared width, as the pinned
            // validator's array-literal branch does.
            params.insert(name.into(), ParamValue::vector(components, keep_precision));
        }
        "string" => {
            let Evaluated::String(value) = value else {
                return Err(fail("must be a string".into()));
            };
            if from_string || is_default {
                let normalized = resolve_string_choice(name, spec, &value)
                    .map_err(|message| DslError::new(message, loc))?;
                params.insert(name.into(), ParamValue::String(normalized));
                return Ok(());
            }
            // A bare name is a member expression or a non-key identifier,
            // which the pinned validator refuses on a string parameter. A
            // plain identifier without choices takes the reference's own
            // S001 diagnostic: "String parameter '<name>' requires a quoted
            // string literal, got Ident".
            let Some(choices) = spec.metadata.get("choices").and_then(JsonValue::as_object) else {
                if !value.contains('.') {
                    return Err(DslError {
                        code: Some("S001"),
                        ..DslError::new(
                            format!(
                                "String parameter '{name}' requires a quoted string literal, got Ident"
                            ),
                            loc,
                        )
                    });
                }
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
        "volume" | "geometry" => {
            let Evaluated::String(value) = value else {
                return Err(fail(format!("must be a {} reference", spec.parameter_type)));
            };
            if value.is_empty() {
                return Err(fail(format!("must be a {} reference", spec.parameter_type)));
            }
            params.insert(name.into(), ParamValue::String(value));
        }
        other => return Err(fail(format!("has unsupported type {other:?}"))),
    }
    Ok(())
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
    loc: &Location,
) -> Result<i32, DslError> {
    if let Evaluated::String(value) = value {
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

fn parameter_keeps_negative_zero(spec: &ParameterSpec, value: &Evaluated) -> bool {
    matches!(
        spec.parameter_type.as_str(),
        "int" | "enum" | "member" | "palette"
    ) && matches!(value, Evaluated::Number(number) if *number == 0.0 && number.is_sign_negative())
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

// Upstream's parser makes osc() an oscillator only when it has a `type:`
// keyword, an oscKind member as its first positional, no arguments at all, or
// keywords that are all oscillator fields. Any other osc() stays a call to an
// effect named `osc`, which a parameter gives its default with S002, without
// evaluating the call's arguments.
fn is_oscillator_call(call: &DslCall) -> bool {
    let first_positional = call
        .args
        .iter()
        .find(|arg| arg.name.is_none())
        .map(|arg| &arg.value);
    call.args
        .iter()
        .filter_map(|arg| arg.name.as_deref())
        .any(|name| name == "type")
        || matches!(first_positional, Some(DslValue::Identifier { name, .. })
            if name.starts_with("oscKind."))
        || call.args.is_empty()
        || (call.args.iter().filter(|arg| arg.name.is_some()).count() > 0
            && call
                .args
                .iter()
                .filter_map(|arg| arg.name.as_deref())
                .all(|name| OSC_PARAM_ORDER.contains(&name)))
}

// Upstream resolveAutomationEnum(node.oscType, 'oscKind', 0, 0..6, 'osc', 'type'):
// a number, an enum member path or a bare oscKind name gives the kind it names
// when that is one of 0 to 6. Anything else gives undefined, and the caller
// falls back to 0 with S002.
fn osc_type_of(raw_type: &Evaluated, scope: &CompileScope) -> Option<i32> {
    let kind: f64 = match raw_type {
        Evaluated::Number(value) => *value,
        Evaluated::String(raw) if raw.contains('.') => {
            let segments = raw.split('.').map(str::trim).collect::<Vec<_>>();
            resolve_enum_path(&segments, &scope.enums)? as f64
        }
        Evaluated::String(raw) => OSC_KIND_VALUES
            .iter()
            .find(|(_, name)| name == raw)
            .map(|(value, _)| f64::from(*value))?,
        _ => return None,
    };
    if kind.fract() == 0.0 && (0.0..=6.0).contains(&kind) {
        Some(kind as i32)
    } else {
        None
    }
}

// The name upstream's pushDiag appends to the S002 message
// (extractIdentifierName): an identifier or member path, or the literal's
// value, with `[Type]` when the value is falsy or the node has none.
fn osc_type_label(raw_type: &Evaluated, node: Option<&&DslValue>, scope: &CompileScope) -> String {
    let node: Option<&DslValue> = node.map(|node| bound_expression(node, scope));
    match raw_type {
        Evaluated::EffectCall => "osc".into(),
        Evaluated::String(raw) => raw.clone(),
        Evaluated::Number(value) if *value != 0.0 && !value.is_nan() => format_number(*value),
        Evaluated::Number(_) => "[Number]".into(),
        Evaluated::Bool(true) => "true".into(),
        Evaluated::Bool(false) => "[Boolean]".into(),
        Evaluated::Array(_) => {
            if let Some(DslValue::Array {
                hex_color: true,
                values: node_values,
                ..
            }) = node
            {
                let mut all = node_values
                    .iter()
                    .filter_map(|value| match value {
                        DslValue::Number(value) => Some(*value),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                if all.len() == 3 {
                    all.push(1.0);
                }
                return all
                    .iter()
                    .map(|value| format_number(*value))
                    .collect::<Vec<_>>()
                    .join(",");
            }
            if let Some(DslValue::Vector { width, .. }) = node {
                return format!("vec{width}");
            }
            "[ArrayLiteral]".into()
        }
        Evaluated::Automation(_) => "[Oscillator]".into(),
        Evaluated::Undefined | Evaluated::Surface(_) => {
            let name = match node {
                Some(DslValue::Call(call)) => Some(call.name.as_str()),
                _ => None,
            };
            let node_type = match name {
                Some("osc") => Some("Oscillator"),
                Some("midi") => Some("Midi"),
                Some("audio") => Some("Audio"),
                _ => None,
            };
            format!("[{}]", node_type.unwrap_or("unknown"))
        }
    }
}

// Formats a number like upstream's String(number): integers without a
// fractional part, everything else in its shortest round-trip form, and the
// non-finite values by name.
fn format_number(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    if value == value.trunc() && value.abs() < 1.0e15 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

// The node's own location when it carries one, else the call's (upstream
// `fields.type?.loc ?? call.loc`).
fn value_or_call_loc<'a>(node: Option<&&'a DslValue>, call_loc: &'a Location) -> &'a Location {
    match node {
        Some(
            DslValue::Identifier { loc, .. }
            | DslValue::Array { loc, .. }
            | DslValue::Vector { loc, .. }
            | DslValue::Unary { loc, .. }
            | DslValue::Binary { loc, .. },
        ) => loc,
        Some(DslValue::Call(call)) => &call.loc,
        Some(DslValue::Chain(chain)) => &chain.loc,
        Some(DslValue::Surface(surface)) => &surface.loc,
        _ => call_loc,
    }
}

fn compile_oscillator(
    call: &DslCall,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
) -> Result<AutomationValue, DslError> {
    // Compiles an `osc(...)` value-position call into the automation value shape
    // the runtime evaluator consumes, mirroring upstream's parser
    // transformOscInvocation plus the validator's compileAutomationDescriptor:
    // positional args fill type/min/max/speed/offset/seed in order, kwargs
    // select by name, every field defaults as upstream defaults, min/max clamp
    // into [0,1], nested osc() fields are allowed, positionals past the sixth
    // slot are dropped, and the oscType resolves as upstream
    // resolveAutomationEnum does (see osc_type_of). Invalid programs throw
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
    let mut positional = Vec::new();
    for argument in &call.args {
        if let Some(name) = &argument.name {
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
        } else {
            positional.push(&argument.value);
        }
    }
    // Positionals left after the six slots are filled bind to nothing and are
    // never evaluated, with no diagnostic (upstream transformOscInvocation).
    let mut pos_cursor = 0usize;
    for param_name in OSC_PARAM_ORDER {
        if !fields.contains_key(param_name) && pos_cursor < positional.len() {
            fields.insert(param_name, positional[pos_cursor]);
            pos_cursor += 1;
        }
    }

    let mut raw_type_from_string = false;
    let raw_type = match fields.get("type") {
        Some(node) => evaluate_value(
            node,
            scope,
            depth + 1,
            resolving,
            Some(&mut raw_type_from_string),
        )?,
        None => Evaluated::Number(0.0),
    };
    if let (Evaluated::String(raw), true) = (&raw_type, raw_type_from_string) {
        let base_message = "String literal not allowed for osc() type";
        let label = if raw.is_empty() {
            "[String]"
        } else {
            raw.as_str()
        };
        let message = if base_message.contains(label) {
            base_message.to_string()
        } else {
            format!("{base_message}: '{label}'")
        };
        return Err(DslError {
            code: Some("S001"),
            ..DslError::new(message, value_or_call_loc(fields.get("type"), &call.loc))
        });
    }
    let osc_type = osc_type_of(&raw_type, scope).unwrap_or_else(|| {
        let base_message = "osc() type must resolve to a supported enum value";
        let label = osc_type_label(&raw_type, fields.get("type"), scope);
        let message = if !label.is_empty() && !base_message.contains(&label) {
            format!("{base_message}: '{label}'")
        } else {
            base_message.to_string()
        };
        scope.diagnostics.push(DslDiagnostic {
            code: "S002",
            severity: "warning",
            message,
        });
        0
    });

    let number_field = |node: Option<&&DslValue>,
                        name: &str,
                        fallback: f64,
                        clamp: bool,
                        scope: &mut CompileScope|
     -> Result<AutomationField, DslError> {
        let Some(node) = node else {
            return Ok(AutomationField::Number(fallback));
        };
        let value = evaluate_value(node, scope, depth + 1, resolving, None)?;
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

    fn definition_with_alias() -> EffectDefinition {
        EffectDefinition {
            namespace: "points".into(),
            func: "test".into(),
            kind: "filter".into(),
            domain: "image".into(),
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
            texture_order: vec![],
            output_tex: None,
            output_xyz: None,
            output_vel: None,
            output_rgba: None,
            textures: BTreeMap::new(),
            passes: vec![],
            iterated: false,
            external_texture: None,
            output_tex3d: None,
            output_geo: None,
            loop_role: None,
            param_aliases: Some(BTreeMap::from([(
                "alias".to_string(),
                "canonical".to_string(),
            )])),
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
            loc: loc(),
            from_string: false,
            from_enum_identifier: false,
        }
    }

    #[test]
    fn alias_resolves_and_canonical_wins() {
        let definition = definition_with_alias();
        let args = vec![named("alias", Evaluated::Number(10.0))];
        let bindings = BTreeMap::new();
        let normalized =
            normalize_arguments("points/test", &definition, &args, &bindings, &loc()).unwrap();
        assert_eq!(
            normalized.params.get("canonical"),
            Some(&ParamValue::Int(10))
        );

        // An explicitly supplied canonical name wins over the alias.
        let args = vec![
            named("canonical", Evaluated::Number(20.0)),
            named("alias", Evaluated::Number(10.0)),
        ];
        let bindings = BTreeMap::new();
        let normalized =
            normalize_arguments("points/test", &definition, &args, &bindings, &loc()).unwrap();
        assert_eq!(
            normalized.params.get("canonical"),
            Some(&ParamValue::Int(20))
        );
    }

    #[test]
    fn positional_hex_colors_fill_scalar_rgb_slots_and_respect_earlier_keywords() {
        // The shipped catalog has no scalar r/g/b triple. Use the same custom
        // parameter definition as the CPU compiler's rgbprobe fixture.
        let mut definition = definition_with_alias();
        definition.param_names = ["r", "g", "b", "a", "x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        definition.params = definition
            .param_names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    ParameterSpec {
                        parameter_type: "float".into(),
                        default: serde_json::json!(1),
                        uniform: None,
                        define: None,
                        metadata: BTreeMap::new(),
                    },
                )
            })
            .collect();
        let color = [128.0_f32 / 255.0, 64.0 / 255.0, 32.0 / 255.0];
        for (source, expected) in [
            (
                "rgbprobe(#804020, .1, .2, .7)",
                [color[0], color[1], color[2], 0.7, 1.0],
            ),
            (
                "let c=#804020; let t=rgbprobe(c); let u=t(g:.25); let c=#fff; u(_id:'u')",
                [color[0], 0.25, color[2], 1.0, 1.0],
            ),
            (
                "let t=rgbprobe(r:.25); let u=t(#804020,.6); u(_id:'u')",
                [0.25, 0.6, 1.0, 1.0, 1.0],
            ),
            (
                "let t=rgbprobe(_id:'t'); t(#804020)",
                [color[0], color[1], color[2], 1.0, 1.0],
            ),
        ] {
            let ast = parse_dsl(source, "rgb.dsl").unwrap();
            let mut scope = CompileScope {
                catalog: effect_catalog().unwrap(),
                search: vec![],
                bindings: BTreeMap::new(),
                pending_names: None,
                pending: None,
                inline_count: 0,
                diagnostics: Vec::new(),
                enums: enum_tables(effect_catalog().unwrap()),
            };
            for binding in &ast.bindings {
                declare_binding(binding, &mut scope).unwrap();
            }
            let DslStatement::Chain(chain) = &ast.statements[0] else {
                unreachable!()
            };
            let DslChainElement::Call(call) = &chain.calls[0] else {
                unreachable!()
            };
            let mut partial = match scope.bindings.get(&call.name) {
                Some(Binding::Partial(p)) => merge_partial(p, call),
                _ => Partial {
                    call: call.clone(),
                    color_splat_limit: None,
                    partial_args: PartialArgs::default(),
                    unbound_refs: Vec::new(),
                },
            };
            let call = &mut partial.call;
            call.args.retain(|arg| arg.name.as_deref() != Some("_id"));
            call.args = effect_arguments(call, &definition, &scope, partial.color_splat_limit);
            let args = resolve_args(call, Some(&definition), &mut scope).unwrap();
            let result = normalize_arguments(
                "filter/rgbprobe",
                &definition,
                &args,
                &scope.bindings,
                &loc(),
            )
            .unwrap();
            for (name, number) in definition.param_names.iter().zip(expected) {
                assert_eq!(result.params[name], ParamValue::Float(number), "{source}");
            }
        }
    }

    fn finite_probe() -> EffectDefinition {
        let spec = |parameter_type: &str, default: JsonValue| ParameterSpec {
            parameter_type: parameter_type.into(),
            default,
            uniform: None,
            define: None,
            metadata: BTreeMap::new(),
        };
        let bounded = |parameter_type: &str, default: JsonValue| {
            let mut spec = spec(parameter_type, default);
            spec.metadata.insert("min".into(), serde_json::json!(0));
            spec.metadata.insert("max".into(), serde_json::json!(10));
            spec
        };
        let mut sweeping = spec("float", serde_json::json!(2));
        sweeping
            .metadata
            .insert("defaultFrom".into(), serde_json::json!("f"));
        let params = BTreeMap::from([
            ("f".to_string(), spec("float", serde_json::json!(1))),
            ("fb".to_string(), bounded("float", serde_json::json!(1))),
            ("df".to_string(), sweeping),
            ("i".to_string(), bounded("int", serde_json::json!(1))),
            ("v2".to_string(), spec("vec2", serde_json::json!([0, 0]))),
            ("v3".to_string(), spec("vec3", serde_json::json!([0, 0, 0]))),
            (
                "v4".to_string(),
                spec("vec4", serde_json::json!([0, 0, 0, 1])),
            ),
            (
                "col".to_string(),
                spec("color", serde_json::json!([1, 1, 1])),
            ),
        ]);
        EffectDefinition {
            namespace: "synth".into(),
            func: "finiteprobe".into(),
            kind: "generator".into(),
            domain: "image".into(),
            param_names: params.keys().cloned().collect(),
            params,
            texture_order: vec![],
            output_tex: None,
            output_xyz: None,
            output_vel: None,
            output_rgba: None,
            textures: BTreeMap::new(),
            passes: vec![],
            iterated: false,
            external_texture: None,
            output_tex3d: None,
            output_geo: None,
            loop_role: None,
            param_aliases: None,
        }
    }

    // Compiles one probe call through the argument resolver and the parameter
    // normalizer, the two stages the pinned validator's contract spans.
    type ProbeResult = (BTreeMap<String, ParamValue>, Vec<(String, String)>);

    fn probe_compile(body: &str) -> Result<ProbeResult, DslError> {
        let source = format!("search synth\n{body}.write(o0)\nrender(o0)");
        let definition = finite_probe();
        let ast = parse_dsl(&source, "probe.dsl")?;
        let mut scope = CompileScope {
            catalog: effect_catalog().unwrap(),
            search: ast.search.clone(),
            bindings: BTreeMap::new(),
            pending_names: None,
            pending: None,
            inline_count: 0,
            diagnostics: Vec::new(),
            enums: enum_tables(effect_catalog().unwrap()),
        };
        for binding in &ast.bindings {
            declare_binding(binding, &mut scope)?;
        }
        let DslStatement::Chain(chain) = &ast.statements[0] else {
            unreachable!("probe source starts with a chain")
        };
        let DslChainElement::Call(call) = &chain.calls[0] else {
            unreachable!("probe source starts with a call")
        };
        let mut call = call.clone();
        call.args = effect_arguments(&call, &definition, &scope, None);
        let args = resolve_args(&call, Some(&definition), &mut scope)?;
        let normalized = normalize_arguments(
            "synth/finiteprobe",
            &definition,
            &args,
            &scope.bindings,
            &loc(),
        )?;
        Ok((
            normalized.params,
            scope
                .diagnostics
                .iter()
                .map(|entry| (entry.code.to_string(), entry.message.clone()))
                .collect(),
        ))
    }

    fn probe_vector(
        body: &str,
        key: &str,
    ) -> Result<(ParamValue, Vec<(String, String)>), DslError> {
        probe_compile(body).map(|(params, diagnostics)| (params[key].clone(), diagnostics))
    }

    #[test]
    fn numeric_parameters_take_their_default_on_a_non_finite_result() {
        for (body, key, expected, got) in [
            (
                "finiteprobe(f: 1 / 0)",
                "f",
                ParamValue::Float(1.0),
                "Infinity",
            ),
            (
                "finiteprobe(f: -1 / 0)",
                "f",
                ParamValue::Float(1.0),
                "-Infinity",
            ),
            ("finiteprobe(f: 0 / 0)", "f", ParamValue::Float(1.0), "NaN"),
            (
                "finiteprobe(fb: 0 / 0)",
                "fb",
                ParamValue::Float(1.0),
                "NaN",
            ),
            ("finiteprobe(i: 1 / 0)", "i", ParamValue::Int(1), "Infinity"),
        ] {
            let (params, diagnostics) = probe_compile(body).unwrap();
            assert_eq!(params[key], expected, "{body}");
            assert_eq!(
                diagnostics,
                [(
                    "S002".to_string(),
                    format!(
                        "Argument out of range for '{key}' in finiteprobe() (got {got}, requires a finite number)"
                    ),
                )],
                "{body}"
            );
        }
    }

    #[test]
    fn a_numeric_default_from_reads_the_referenced_argument_first() {
        let sibling = probe_compile("finiteprobe(f: 4, df: 1 / 0)").unwrap();
        assert_eq!(sibling.0["f"], ParamValue::Float(4.0));
        assert_eq!(sibling.0["df"], ParamValue::Float(4.0));
        assert_eq!(
            sibling
                .1
                .iter()
                .map(|(code, _)| code.as_str())
                .collect::<Vec<_>>(),
            ["S002"]
        );
        let alone = probe_compile("finiteprobe(df: 1 / 0)").unwrap();
        assert_eq!(alone.0["f"], ParamValue::Float(1.0));
        assert_eq!(alone.0["df"], ParamValue::Float(2.0));
    }

    #[test]
    fn vec2_parameters_validate_their_constructor_and_other_forms() {
        for (body, expected, warnings) in [
            ("finiteprobe(v2: 5)", ParamValue::Vector(vec![0.0, 0.0]), 1),
            (
                "finiteprobe(v2: true)",
                ParamValue::Vector(vec![0.0, 0.0]),
                1,
            ),
            (
                "finiteprobe(v2: vec2(1 / 0, 0 / 0))",
                ParamValue::Vector(vec![0.0, 0.0]),
                2,
            ),
            (
                "finiteprobe(v2: vec2(32, 1 / 0))",
                ParamValue::Vector(vec![0.0, 0.0]),
                1,
            ),
            (
                "finiteprobe(v2: vec2(\"x\", 256))",
                ParamValue::Vector(vec![0.0, 256.0]),
                1,
            ),
            (
                "finiteprobe(v2: vec2(32, 24))",
                ParamValue::Vector(vec![32.0, 24.0]),
                0,
            ),
        ] {
            let (value, diagnostics) = probe_vector(body, "v2").unwrap();
            assert_eq!(value, expected, "{body}");
            assert_eq!(diagnostics.len(), warnings, "{body}");
            assert!(diagnostics.iter().all(|(code, _)| code == "S002"), "{body}");
        }
        for (body, code, message) in [
            (
                "finiteprobe(v2: \"bad\")",
                "S001",
                "String literal not allowed for vec2 parameter 'v2'",
            ),
            (
                "finiteprobe(v2: missingVar)",
                "S003",
                "Variable used before assignment: 'missingVar'",
            ),
            (
                "let z = \"x\"\nfiniteprobe(v2: z)",
                "S001",
                "String literal not allowed for vec2 parameter 'v2'",
            ),
        ] {
            let error = probe_compile(body).unwrap_err();
            assert_eq!(error.code, Some(code), "{body}");
            assert!(error.message.contains(message), "{body}: {}", error.message);
        }
    }

    #[test]
    fn array_literals_keep_their_length_and_a_hex_color_supplies_alpha() {
        let (wide, diagnostics) = probe_vector("finiteprobe(v3: [1, 2])", "v3").unwrap();
        assert_eq!(wide, ParamValue::Vector(vec![1.0, 2.0]));
        assert!(diagnostics.is_empty());
        let (extra, _) = probe_vector("finiteprobe(v4: [1, 2, 3, 4, 5])", "v4").unwrap();
        assert_eq!(extra, ParamValue::Vector(vec![1.0, 2.0, 3.0, 4.0, 5.0]));
        for (body, key, expected) in [
            (
                "finiteprobe(v3: #ff000080)",
                "v3",
                ParamValue::Vector(vec![1.0, 0.0, 0.0]),
            ),
            (
                "finiteprobe(v3: #ff0000)",
                "v3",
                ParamValue::Vector(vec![1.0, 0.0, 0.0]),
            ),
            (
                "finiteprobe(v4: #ff0000)",
                "v4",
                ParamValue::Vector(vec![1.0, 0.0, 0.0, 1.0]),
            ),
            (
                "finiteprobe(v4: #ff000080)",
                "v4",
                ParamValue::Vector(vec![1.0, 0.0, 0.0, 128.0 / 255.0]),
            ),
        ] {
            let (value, diagnostics) = probe_vector(body, key).unwrap();
            assert_eq!(value, expected, "{body}");
            assert!(diagnostics.is_empty(), "{body}: {diagnostics:?}");
        }
        let (replaced, diagnostics) = probe_vector("finiteprobe(v3: [1, \"x\", 3])", "v3").unwrap();
        assert_eq!(replaced, ParamValue::Vector(vec![1.0, 0.0, 3.0]));
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, _)| code.as_str())
                .collect::<Vec<_>>(),
            ["S002"]
        );
    }

    #[test]
    fn an_array_literal_supplies_any_parameter_type() {
        // The reference's array-literal branch precedes its per-type branches,
        // so a numeric parameter keeps the array and a non-number element
        // becomes 0 with S002.
        let (value, diagnostics) = probe_vector("finiteprobe(f: [1, 2])", "f").unwrap();
        assert_eq!(value, ParamValue::Vector(vec![1.0, 2.0]));
        assert!(diagnostics.is_empty());
        let (value, diagnostics) = probe_vector("finiteprobe(i: ['x'])", "i").unwrap();
        assert_eq!(value, ParamValue::Vector(vec![0.0]));
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, _)| code.as_str())
                .collect::<Vec<_>>(),
            ["S002"]
        );
    }

    #[test]
    fn vector_and_color_parameters_take_a_fresh_default_on_a_non_finite_component() {
        for (body, key, expected) in [
            (
                "finiteprobe(v2: vec2(1 / 0, 0 / 0))",
                "v2",
                ParamValue::Vector(vec![0.0, 0.0]),
            ),
            (
                "finiteprobe(v3: vec3(1 / 0, 0 / 0, 1))",
                "v3",
                ParamValue::Vector(vec![0.0, 0.0, 0.0]),
            ),
            (
                "finiteprobe(v4: vec4(1 / 0, 0 / 0, 1, 1))",
                "v4",
                ParamValue::Vector(vec![0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "finiteprobe(col: [1 / 0, 0 / 0, 0])",
                "col",
                ParamValue::Vector(vec![1.0, 1.0, 1.0]),
            ),
            (
                "finiteprobe(col: vec3(1 / 0, 0 / 0, 0))",
                "col",
                ParamValue::Vector(vec![1.0, 1.0, 1.0]),
            ),
            (
                "finiteprobe(col: vec4(1 / 0, 0 / 0, 0, 1))",
                "col",
                ParamValue::Vector(vec![1.0, 1.0, 1.0]),
            ),
        ] {
            let (value, diagnostics) = probe_vector(body, key).unwrap();
            assert_eq!(value, expected, "{body}");
            assert!(!diagnostics.is_empty(), "{body}");
            assert!(
                diagnostics.iter().all(|(code, message)| code == "S002"
                    && message.contains("requires a finite number")),
                "{body}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn undefined_alias_skipped() {
        let definition = definition_with_alias();
        let args = vec![named("alias", Evaluated::Undefined)];
        let bindings = BTreeMap::new();
        let normalized =
            normalize_arguments("points/test", &definition, &args, &bindings, &loc()).unwrap();
        // An undefined alias value is skipped so the canonical parameter keeps
        // its declared default, as upstream's parameter loop does.
        assert_eq!(
            normalized.params.get("canonical"),
            Some(&ParamValue::Int(5))
        );
    }
}
