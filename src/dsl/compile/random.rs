use super::{CompileScope, DslCall, DslError, DslValue, Evaluated, draws, evaluate_value};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn child(
    node: &DslValue,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
    segment: &str,
) -> Result<Evaluated, DslError> {
    let previous = scope.value_key.take();
    scope.value_key = previous
        .as_ref()
        .map(|prefix| format!("{prefix}/{segment}"));
    let value = evaluate_value(node, scope, depth, resolving);
    scope.value_key = previous;
    value
}

fn choice_names(call: &DslCall, scope: &CompileScope) -> Result<Vec<String>, DslError> {
    let error = |message: &str| DslError::new(format!("S012: choices(): {message}"), &call.loc);
    if scope.bindings.contains_key("choices") {
        return Err(error("'choices' is a variable here and cannot be called"));
    }
    let [effect, param] = call.args.as_slice() else {
        return Err(error("expected an effect and a parameter"));
    };
    let (
        DslValue::Identifier {
            name: effect_name, ..
        },
        DslValue::Identifier {
            name: param_name, ..
        },
    ) = (&effect.value, &param.value)
    else {
        return Err(error("expected an effect and a parameter"));
    };
    if effect.name.is_some() || param.name.is_some() {
        return Err(error("expected an effect and a parameter"));
    }
    let mut candidates = scope
        .search
        .iter()
        .filter_map(|ns| scope.catalog.effects.get(&format!("{ns}/{effect_name}")));
    let definition = if let Some((namespace, name)) = effect_name.split_once('.') {
        scope.catalog.effects.get(&format!("{namespace}/{name}"))
    } else {
        let first = candidates.next();
        if candidates.next().is_some() {
            return Err(error(&format!("effect name '{effect_name}' is ambiguous")));
        }
        first
    }
    .ok_or_else(|| error(&format!("unknown effect '{effect_name}'")))?;
    let spec = definition.params.get(param_name).ok_or_else(|| {
        error(&format!(
            "effect '{effect_name}' has no parameter named '{param_name}'"
        ))
    })?;
    let names: Vec<_> =
        if let Some(order) = spec.metadata.get("choiceOrder").and_then(Value::as_array) {
            order
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        } else {
            spec.metadata
                .get("choices")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|choices| choices.keys())
                .filter(|name| !name.ends_with(':'))
                .cloned()
                .collect()
        };
    if names.is_empty() {
        return Err(error(&format!(
            "parameter '{param_name}' of '{effect_name}' has no choices"
        )));
    }
    Ok(names)
}

fn roll(
    call: &DslCall,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
) -> Result<u32, DslError> {
    let name = call.name.as_str();
    let error = |message: &str| DslError::new(format!("S012: {message}"), &call.loc);
    if scope.bindings.contains_key(name) {
        return Err(error(&format!(
            "'{name}' is a variable here and cannot be called"
        )));
    }
    if name == "choices" {
        choice_names(call, scope)?;
        return Err(error(
            "choices() produced a list where a single value was expected. Wrap it in pick()",
        ));
    }
    let Some(key) = scope.value_key.as_deref() else {
        return Err(DslError::new(
            format!("S013: A random call is not allowed here: {name}()"),
            &call.loc,
        ));
    };
    let own = call
        .args
        .iter()
        .rev()
        .find(|arg| arg.name.as_deref() == Some("seed"));
    let draw = if let Some(arg) = own {
        let seed = match &arg.value {
            DslValue::Number(n) => Some(*n),
            DslValue::Identifier { .. } => {
                match child(&arg.value, scope, depth, resolving, "k:seed")? {
                    Evaluated::Number(n) => Some(n),
                    _ => None,
                }
            }
            _ => None,
        };
        let seed = seed
            .filter(|n| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(n))
            .ok_or_else(|| {
                error(&format!(
                    "{name}(seed:) must be a whole number from 0 to 4294967295"
                ))
            })?;
        draws::draw(seed as u32, "pin")
    } else {
        draws::draw(scope.seed.unwrap_or(0), key)
    };
    Ok(draw)
}

pub(super) enum Selection<'a> {
    Scalar(Evaluated),
    Chain(&'a DslValue),
}

// Chain options are compiled only if selected. Scalar options draw at
// their argument slots, including the options that lose.
pub(super) fn select<'a>(
    call: &'a DslCall,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
) -> Result<Selection<'a>, DslError> {
    let error = |message: &str| DslError::new(format!("S012: {message}"), &call.loc);
    let draw = roll(call, scope, depth, resolving)?;
    let mut items = Vec::new();
    for (i, arg) in call
        .args
        .iter()
        .filter(|arg| arg.name.as_deref() != Some("seed"))
        .enumerate()
    {
        if let Some(field) = &arg.name {
            return Err(error(&format!("pick() has no argument '{field}'")));
        }
        if let DslValue::Call(options) = &arg.value {
            if options.name == "choices" {
                items.extend(
                    choice_names(options, scope)?
                        .into_iter()
                        .map(|name| Selection::Scalar(Evaluated::Identifier(name))),
                );
                continue;
            }
        }
        if let DslValue::Call(inner) = &arg.value {
            if inner.name == "pick" {
                let previous = scope.value_key.take();
                scope.value_key = previous.as_ref().map(|key| format!("{key}/a{i}"));
                let item = select(inner, scope, depth, resolving);
                scope.value_key = previous;
                items.push(item?);
                continue;
            }
        }
        if matches!(arg.value, DslValue::Chain(_))
            || matches!(&arg.value,DslValue::Identifier{name,loc} if matches!(scope.bound(name,loc),Some(super::Binding::Partial(_)|super::Binding::Chain(_))))
        {
            items.push(Selection::Chain(&arg.value));
        } else {
            items.push(Selection::Scalar(child(
                &arg.value,
                scope,
                depth,
                resolving,
                &format!("a{i}"),
            )?));
        }
    }
    if items.is_empty() {
        return Err(error("pick() needs at least one value"));
    }

    Ok(items.swap_remove(draw as usize % items.len()))
}

pub(super) fn resolve(
    call: &DslCall,
    scope: &mut CompileScope,
    depth: usize,
    resolving: &[String],
) -> Result<Evaluated, DslError> {
    let name = call.name.as_str();
    if name == "pick" {
        return match select(call, scope, depth, resolving)? {
            Selection::Scalar(value) => Ok(value),
            Selection::Chain(expr) => evaluate_value(expr, scope, depth, resolving),
        };
    }
    let draw = roll(call, scope, depth, resolving)?;
    let error = |message: &str| DslError::new(format!("S012: {message}"), &call.loc);

    let fields: &[&str] = match name {
        "rand" | "randInt" => &["min", "max"],
        "chance" => &["p"],
        "randColor" => &["h", "s", "v"],
        _ => unreachable!(),
    };
    let mut values = BTreeMap::new();
    let mut index = 0;
    for arg in &call.args {
        let field = match arg.name.as_deref() {
            Some("seed") => continue,
            Some(field) if fields.contains(&field) => field,
            Some(field) => return Err(error(&format!("{name}() has no argument '{field}'"))),
            None => {
                let field = fields.get(index).ok_or_else(|| {
                    error(&format!(
                        "{name}() takes at most {} arguments",
                        fields.len()
                    ))
                })?;
                index += 1;
                *field
            }
        };
        let Evaluated::Number(n) =
            child(&arg.value, scope, depth, resolving, &format!("k:{field}"))?
        else {
            return Err(error(&format!("{name}() requires a numeric argument")));
        };
        if !n.is_finite() {
            return Err(error(&format!("{name}() requires finite arguments")));
        }
        values.insert(field, n);
    }
    let bounds = (values.get("min"), values.get("max"));
    match name {
        "rand" => {
            let (min, max) = match bounds {
                (None, None) => (0.0, 1.0),
                (Some(min), Some(max)) => (*min, *max),
                _ => return Err(error("rand(min, max) requires both bounds or neither")),
            };
            Ok(Evaluated::Number(min + draws::fraction(draw) * (max - min)))
        }
        "randInt" => {
            let (Some(min), Some(max)) = bounds else {
                return Err(error("randInt(min, max) requires exactly 2 arguments"));
            };
            for bound in [min, max] {
                if bound.fract() != 0.0 {
                    return Err(error("randInt(min, max) requires whole-number bounds"));
                }
                if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(bound) {
                    return Err(error(
                        "randInt(min, max) bounds must be from -2147483648 to 2147483647",
                    ));
                }
            }
            Ok(Evaluated::Number(f64::from(draws::integer(
                draw,
                *min as i32,
                *max as i32,
            ))))
        }
        "chance" => {
            let Some(p) = values.get("p") else {
                return Err(error("chance(p) requires a probability"));
            };
            if !(0.0..=1.0).contains(p) {
                return Err(error("chance(p): the probability must be between 0 and 1"));
            }
            Ok(Evaluated::Bool(draws::chance(draw, *p)))
        }
        "randColor" => {
            let component = |field: &str| {
                values
                    .get(field)
                    .copied()
                    .unwrap_or_else(|| draws::color_component(draw, field))
            };
            let (h, s, v) = (component("h"), component("s"), component("v"));
            if !(0.0..=1.0).contains(&s) || !(0.0..=1.0).contains(&v) {
                return Err(error("randColor(): s and v must be between 0 and 1"));
            }
            let channel = |offset: f64| {
                let k = (offset + 6.0 * (h - h.floor())) % 6.0;
                let value = v - v * s * k.min(4.0 - k).clamp(0.0, 1.0);
                Evaluated::Number((value * 255.0 + 0.5).floor().clamp(0.0, 255.0) / 255.0)
            };
            Ok(Evaluated::Array(vec![
                channel(5.0),
                channel(3.0),
                channel(1.0),
                Evaluated::Number(1.0),
            ]))
        }
        _ => unreachable!(),
    }
}
