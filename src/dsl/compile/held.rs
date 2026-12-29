//! Retain the declarations visible at each reference in an effect let.
//! Statement uses can override arguments without rebinding the stored nodes.
use super::{
    Binding, CompileScope, DslBinding, DslCall, DslChain, DslChainElement, DslError, DslValue,
    Location, Partial, PartialKey, call_definition, draws, element_id, merge_partial,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

#[derive(Default, Debug, Clone)]
pub(super) struct Captures {
    bindings: BTreeMap<usize, Binding>,
    keys: BTreeMap<usize, String>,
    inline: BTreeSet<usize>,
    // A declaration whose callee named no effect holds its own let prefix and
    // the label of that callee. A later copy that resolves the callee to an
    // effect draws under this declaration rather than opening a new let key.
    declared: Option<(String, String)>,
    // The declaration named the effect it calls (`let noise = noise()`), so it
    // owns an element rather than aliasing the built-in name. A copy of it is
    // that declaration's next element. Set by `partial()` from the declaration
    // name and the callee it names; `copy()` never infers it from the binding.
    self_named: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Chain {
    pub(super) chain: DslChain,
    pub(super) saved: Rc<Captures>,
    pub(super) chosen: bool,
}

impl CompileScope {
    pub(super) fn bound(&self, name: &str, loc: &Location) -> Option<&Binding> {
        self.saved
            .iter()
            .rev()
            .find_map(|saved| saved.bindings.get(&loc.index))
            .or_else(|| self.bindings.get(name))
    }

    pub(super) fn call_binding(&self, call: &DslCall) -> Option<Binding> {
        let binding = self.bound(&call.name, &call.loc)?;
        if let Binding::Alias(name) = binding {
            if let Some(partial @ Binding::Partial(_)) = self.bindings.get(name) {
                return Some(partial.clone());
            }
        }
        Some(binding.clone())
    }

    pub(super) fn saved_key(&self, call: &DslCall) -> Option<String> {
        self.saved
            .iter()
            .rev()
            .find_map(|saved| saved.keys.get(&call.loc.index))
            .cloned()
    }

    pub(super) fn counted(&self, call: &DslCall) -> bool {
        self.saved
            .iter()
            .any(|saved| saved.inline.contains(&call.loc.index))
    }
}

impl Captures {
    fn value(
        &mut self,
        expr: &DslValue,
        scope: &mut CompileScope,
        count: bool,
    ) -> Result<(), DslError> {
        match expr {
            DslValue::Identifier { name, loc } => {
                if let Some(binding) = scope.bound(name, loc).cloned() {
                    if let Binding::Chain(chain) = &binding {
                        if count && chain.chosen {
                            self.record(&chain.chain, scope, None, true)?;
                        }
                    }
                    self.bindings.insert(loc.index, binding);
                }
            }
            DslValue::Chain(chain) => self.record(chain, scope, None, count)?,
            DslValue::Call(call) => self.arguments(call, scope, count)?,
            DslValue::Array { values, .. } | DslValue::Vector { values, .. } => {
                for item in values {
                    self.value(item, scope, count)?;
                }
            }
            DslValue::Unary { argument, .. } => self.value(argument, scope, count)?,
            DslValue::Binary { left, right, .. } => {
                self.value(left, scope, count)?;
                self.value(right, scope, count)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn arguments(
        &mut self,
        call: &DslCall,
        scope: &mut CompileScope,
        count: bool,
    ) -> Result<(), DslError> {
        for arg in draws::last_args(call) {
            self.value(&arg.value, scope, count)?;
        }
        Ok(())
    }

    fn record(
        &mut self,
        chain: &DslChain,
        scope: &mut CompileScope,
        prefix: Option<&str>,
        count: bool,
    ) -> Result<(), DslError> {
        for entry in &chain.calls {
            let DslChainElement::Call(call) = entry else {
                continue;
            };
            let index = call.loc.index;
            let mut named = call.clone();
            let bound = scope.call_binding(call);
            if let Some(Binding::Alias(name)) = &bound {
                named.name = name.clone();
            }
            if let Some(binding) = bound {
                let partial = matches!(binding, Binding::Partial(_));
                self.bindings.insert(index, binding);
                if partial {
                    self.inline.insert(index);
                    self.arguments(call, scope, count)?;
                    continue;
                }
            }
            if let Some(def) = call_definition(&named, scope) {
                let origin = if scope.legacy_1x {
                    None
                } else {
                    draws::origin(call, def)?
                };
                let op = draws::operation(def, origin);
                let func = op.rsplit('.').next().unwrap_or(&op);
                if count {
                    let label = scope.names.occurrence(func);
                    if let Some(prefix) = prefix {
                        self.keys.insert(
                            index,
                            format!("{prefix}/{op}@{}", element_id(call).unwrap_or(&label)),
                        );
                    }
                }
                self.inline.insert(index);
            }
            self.arguments(call, scope, count)?;
        }
        Ok(())
    }
}

pub(super) fn chain(
    chain: &DslChain,
    scope: &mut CompileScope,
    name: Option<&str>,
) -> Result<Binding, DslError> {
    let read = matches!(chain.calls.first(),Some(DslChainElement::Call(call)) if matches!(call.name.as_str(),"read"|"read3d"));
    let prefix = name
        .filter(|_| !read)
        .map(|name| scope.names.let_key(name, true));
    let mut saved = Captures::default();
    saved.record(chain, scope, prefix.as_deref(), name.is_some())?;
    Ok(Binding::Chain(Chain {
        chain: chain.clone(),
        saved: Rc::new(saved),
        chosen: name.is_none(),
    }))
}

pub(super) fn partial(
    name: &str,
    call: &DslCall,
    scope: &mut CompileScope,
) -> Result<Binding, DslError> {
    let mut own = call.clone();
    own.args = draws::last_args(call).cloned().collect();
    let mut prior = None;
    let mut saved = Captures::default();
    let bound = scope.call_binding(call);
    let resolved = match bound.clone() {
        Some(Binding::Alias(alias)) => {
            own.name = alias;
            own.clone()
        }
        Some(Binding::Partial(previous)) => {
            prior = previous.key.map(|key| key.own_name);
            saved
                .bindings
                .extend(previous.saved.bindings.iter().map(|(k, v)| (*k, v.clone())));
            saved.inline.extend(&previous.saved.inline);
            merge_partial(&previous.call, &own)?
        }
        _ => own.clone(),
    };
    // A partial counts one binding index for its own name, so a later `let` of
    // that name draws after it. A call that resolves to no effect definition
    // still counts when it copies a saved chain or partial call: expanding it
    // would otherwise reuse the source's index. Every declaration counts once.
    let definition = call_definition(&resolved, scope);
    // `let noise = noise()` names the effect it calls, so it owns an element
    // and a copy of it is a second element. `let a = noise()` does not.
    let self_named = definition.is_some() && resolved.name == name;
    let counts =
        definition.is_some() || matches!(bound, Some(Binding::Chain(_) | Binding::Partial(_)));
    // Only a resolved effect builds a key from the prefix, and it always counts.
    let prefix = if counts {
        scope.names.let_key(name, true)
    } else {
        String::new()
    };
    let key = if let Some(def) = definition {
        let origin = if scope.legacy_1x {
            None
        } else {
            draws::origin(&resolved, def)?
        };
        let operation = draws::operation(def, origin);
        let occurrence = prior.unwrap_or_else(|| {
            scope
                .names
                .occurrence(operation.rsplit('.').next().unwrap_or(&operation))
        });
        let label = element_id(&own).unwrap_or(&occurrence);
        Some(PartialKey {
            prefix: format!("{prefix}/{operation}"),
            own_name: label.to_owned(),
        })
    } else {
        None
    };
    if key.as_ref().is_none() && counts {
        // The callee named a saved chain or partial, so nothing resolved yet and
        // this declaration has no key. A callee that already holds a declaration
        // label keeps that label: this copy draws as the same element. Otherwise
        // this declaration holds its prefix and the occurrence of the callee's
        // name, so a later copy that does resolve an effect draws under this key
        // instead of opening a new one.
        let prior = match &bound {
            Some(Binding::Partial(previous)) => previous.saved.declared.clone(),
            _ => None,
        };
        // The original declaration key wins for a keyless copy: a callee that
        // already holds a declaration label keeps that label, and a keyed callee
        // keeps the label it was declared under. The copy then draws as the same
        // element. Only a callee with no declaration opens an occurrence here.
        let label = match (element_id(&own), prior) {
            (Some(id), Some(_)) => id.to_owned(),
            (None, Some((_, label))) => label,
            (_, None) => {
                let occurrence = scope.names.occurrence(&own.name);
                element_id(&own).unwrap_or(&occurrence).to_owned()
            }
        };
        saved.declared = Some((prefix, label));
    }
    saved.arguments(&own, scope, true)?;
    saved.self_named = self_named;
    Ok(Binding::Partial(Partial {
        call: resolved,
        key,
        saved: Rc::new(saved),
    }))
}

pub(super) fn chosen(expr: &DslValue, scope: &mut CompileScope) -> Result<Binding, DslError> {
    match expr {
        DslValue::Identifier { name, loc } => Ok(scope
            .bound(name, loc)
            .expect("selected effect binding")
            .clone()),
        DslValue::Chain(value) => chain(value, scope, None),
        _ => unreachable!("only effect references and chains are deferred"),
    }
}

pub(super) fn copy(
    binding: &DslBinding,
    source: &Binding,
    scope: &mut CompileScope,
) -> Result<Binding, DslError> {
    if let Binding::Chain(value) = source {
        if value.chosen {
            if let [DslChainElement::Call(call)] = value.chain.calls.as_slice() {
                if let Some(held @ Binding::Partial(_)) = value.saved.bindings.get(&call.loc.index)
                {
                    scope.names.let_key(&binding.name, true);
                    return Ok(held.clone());
                }
                return partial(&binding.name, call, scope);
            }
            return chain(&value.chain, scope, Some(&binding.name));
        }
        scope.names.let_key(&binding.name, true);
    } else if let Binding::Partial(held) = source {
        // A partial with no key never resolved to an effect definition, so a
        // copy re-declares it: partial() takes the next binding index once for
        // the new name. A keyed partial keeps the source's seed, but it still
        // takes the next binding index for its own name: a later `let` of that
        // name draws after it. Effect-name aliases take no index here.
        if held.key.is_none() {
            // The callee named no effect when the source was declared, but a
            // rebind can make it one. The copy then keeps the declaration's
            // prefix and the callee's label, so it draws under the original
            // declaration and takes no occurrence of its own; it only takes
            // this binding's index.
            if let Some(copied) = follow_declared(held, scope)? {
                scope.names.let_key(&binding.name, true);
                return Ok(Binding::Partial(copied));
            }
            // A copy that still resolves to no effect keeps the source's
            // declaration: it is the same declaration, drawn later.
            let copied = partial(&binding.name, &held.call, scope)?;
            if let Binding::Partial(mut kept) = copied {
                if kept.key.is_none() {
                    Rc::make_mut(&mut kept.saved).declared = held.saved.declared.clone();
                }
                return Ok(Binding::Partial(kept));
            }
            return Ok(copied);
        }
        // A later let can rebind the callee name to another effect. A copy
        // follows the name: it draws what the name means now, keeping the
        // rebound declaration's label and arguments but keyed under its own
        // binding index, so it inherits its own seed instead of drawing the
        // source element again.
        if let Some(redeclared) = rebound(held, &binding.name, scope)? {
            return Ok(Binding::Partial(redeclared));
        }
        // A declaration that named the effect it calls (`let noise = noise()`)
        // owns the element it draws. A copy of it is a second element, and the
        // engine numbers it as a fresh declaration at the copy site would be
        // numbered: the copying name's own let prefix and the next occurrence of
        // the operation. Reusing the source's key would draw the declaration
        // again. A copy of a copy stays on that path, because the copy is itself
        // a declaration of the same call under its own name. A declaration under
        // another name (`let a = noise()`) owns no element, so its copy keeps
        // the source's key.
        if held.saved.self_named {
            let mut call = held.call.clone();
            if let Some(Binding::Alias(alias)) = scope.call_binding(&call) {
                call.name = alias;
            }
            if let Some(def) = call_definition(&call, scope) {
                let origin = if scope.legacy_1x {
                    None
                } else {
                    draws::origin(&call, def)?
                };
                let operation = draws::operation(def, origin);
                let label = element_id(&call)
                    .map(|id| id.to_owned())
                    .or_else(|| held.key.as_ref().map(|key| key.own_name.clone()));
                if let Some(label) = label {
                    let prefix = scope.names.let_key(&binding.name, true);
                    let mut copied = held.clone();
                    copied.call = call;
                    copied.key = Some(PartialKey {
                        prefix: format!("{prefix}/{operation}"),
                        own_name: label,
                    });
                    Rc::make_mut(&mut copied.saved).self_named = true;
                    return Ok(Binding::Partial(copied));
                }
            }
        }
        scope.names.let_key(&binding.name, true);
    }
    Ok(source.clone())
}

// A keyless partial's callee named no effect when the declaration was made, but
// a later rebind of that name can make it an effect (`let c = a()`, then
// `let a = noise`). A copy or a bare use must then draw under the original
// declaration: the stored let prefix and the declaration label, so it is the
// same element rather than a new occurrence. The call is resolved here so the
// operation's origin is known. Returns `None` while the callee still names no
// effect, so the caller keeps the keyless declaration.
pub(super) fn follow_declared(
    held: &Partial,
    scope: &mut CompileScope,
) -> Result<Option<Partial>, DslError> {
    let Some((prefix, label)) = held.saved.declared.clone() else {
        return Ok(None);
    };
    let mut call = held.call.clone();
    // A rebind spells the callee as an alias (`let a = noise`). Follow it until
    // the name resolves to an effect definition; the stored declaration key is
    // built from that definition's operation. A rebind that is itself an effect
    // call (`let a = noise()`) makes the callee a partial, which stays a
    // re-declaration: `copy()` numbers that copy as a new element.
    for _ in 0..8 {
        if call_definition(&call, scope).is_some() {
            break;
        }
        match scope.call_binding(&call) {
            Some(Binding::Alias(alias)) => call.name = alias.clone(),
            _ => break,
        }
    }
    let Some(def) = call_definition(&call, scope) else {
        return Ok(None);
    };
    let origin = if scope.legacy_1x {
        None
    } else {
        draws::origin(&call, def)?
    };
    let operation = draws::operation(def, origin);
    let mut copied = held.clone();
    copied.call = call;
    copied.key = Some(PartialKey {
        prefix: format!("{prefix}/{operation}"),
        own_name: label,
    });
    Ok(Some(copied))
}

// A keyed partial's callee name can be shadowed after its declaration:
// solid. Only a rebind that resolves to a different operation re-declares the
// copy; an unchanged name keeps the source's element, as does a copy of a copy
// whose name still means the same effect.
fn rebound(
    held: &Partial,
    name: &str,
    scope: &mut CompileScope,
) -> Result<Option<Partial>, DslError> {
    let Some(Binding::Partial(current)) = scope.call_binding(&held.call) else {
        return Ok(None);
    };
    let Some(label) = current.key.as_ref().map(|key| key.own_name.clone()) else {
        return Ok(None);
    };
    let Some(def) = call_definition(&current.call, scope) else {
        return Ok(None);
    };
    let origin = if scope.legacy_1x {
        None
    } else {
        draws::origin(&current.call, def)?
    };
    let operation = draws::operation(def, origin);
    // A key's prefix ends in the operation it was declared with.
    let declared = held
        .key
        .as_ref()
        .and_then(|key| key.prefix.rsplit_once('/'))
        .map(|(_, operation)| operation);
    if declared == Some(operation.as_str()) {
        return Ok(None);
    }
    let prefix = scope.names.let_key(name, true);
    let mut copied = current;
    copied.key = Some(PartialKey {
        prefix: format!("{prefix}/{operation}"),
        own_name: label,
    });
    Ok(Some(copied))
}

fn outer_key(binding: &mut Binding, scope: &CompileScope) {
    if let Binding::Partial(partial) = binding {
        if let Some(key) = &mut partial.key {
            key.prefix = scope.names.scoped(&format!("outer/{}", key.prefix));
        }
    }
}

pub(super) fn override_binding(
    name: &str,
    mut value: Binding,
    scope: &mut CompileScope,
) -> Result<Binding, DslError> {
    outer_key(&mut value, scope);
    let Binding::Chain(mut held) = value else {
        return Ok(value);
    };
    for binding in Rc::make_mut(&mut held.saved).bindings.values_mut() {
        outer_key(binding, scope);
    }
    if !held.chosen {
        return Ok(Binding::Chain(held));
    }
    scope.saved.push(held.saved.clone());
    let result = if let [DslChainElement::Call(call)] = held.chain.calls.as_slice() {
        if let Some(Binding::Partial(mut existing)) = scope.call_binding(call) {
            existing.call = merge_partial(&existing.call, call)?;
            Ok(Binding::Partial(existing))
        } else {
            partial(name, call, scope)
        }
    } else {
        chain(&held.chain, scope, Some(name))
    };
    scope.saved.pop();
    result
}
