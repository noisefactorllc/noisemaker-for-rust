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

#[cfg(test)]
mod tests {
    use crate::{ParamValue, RenderStep, compile_dsl};
    use std::collections::BTreeMap;

    // Every case below compiles a whole program and reads the effect params the
    // compiler produced, so the assertions cover the real draw path rather than
    // a re-implementation of it.
    fn params(source: &str) -> BTreeMap<String, ParamValue> {
        compile_dsl(source, "random.dsl")
            .unwrap_or_else(|error| panic!("{source}: {}", error.message))
            .chains
            .into_iter()
            .flat_map(|chain| chain.steps)
            .find_map(|step| match step {
                RenderStep::Effect { params, .. } => Some(params),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{source}: no effect step"))
    }

    fn error(source: &str) -> String {
        match compile_dsl(source, "random.dsl") {
            Ok(_) => panic!("{source}: expected an error"),
            Err(error) => error.message,
        }
    }

    fn number(params: &BTreeMap<String, ParamValue>, name: &str) -> f64 {
        match params.get(name) {
            Some(ParamValue::Float(value)) => f64::from(*value),
            other => panic!("{name}: expected a float, got {other:?}"),
        }
    }

    fn flag(params: &BTreeMap<String, ParamValue>, name: &str) -> bool {
        match params.get(name) {
            Some(ParamValue::Bool(value)) => *value,
            other => panic!("{name}: expected a bool, got {other:?}"),
        }
    }

    fn program(seed: i64, body: &str) -> String {
        format!("search synth\nseed {seed}\n{body}.write(o0)")
    }

    fn value(seed: i64, args: &str) -> f64 {
        number(
            &params(&program(seed, &format!("noise(hueRotation:{args})"))),
            "hueRotation",
        )
    }

    // A pinned `seed:` overrides the program seed, so the same expression keeps
    // its value when only the program seed changes.
    #[test]
    fn pinned_seed_overrides_the_program_seed() {
        let pinned = "rand(1,100,seed:8)";
        assert_eq!(value(4, pinned), value(9, pinned));
        assert_ne!(
            value(4, pinned),
            value(4, "rand(1,100,seed:9)"),
            "a different pin must draw a different value"
        );
    }

    // Reversed float bounds cover the same interval as the forward spelling,
    // mirrored: `rand(10,1)` is `11 - rand(1,10)`.
    #[test]
    fn reversed_float_bounds_mirror_forward_bounds() {
        for seed in 0..8 {
            let forward = value(seed, "rand(1,10)");
            let reversed = value(seed, "rand(10,1)");
            assert!((1.0..=10.0).contains(&forward), "seed {seed}: {forward}");
            assert!((1.0..=10.0).contains(&reversed), "seed {seed}: {reversed}");
            assert!(
                (forward + reversed - 11.0).abs() < 1e-6,
                "seed {seed}: {forward} + {reversed}"
            );
        }
    }

    #[test]
    fn equal_bounds_collapse_to_the_bound() {
        for seed in 0..5 {
            assert_eq!(value(seed, "rand(5,5)"), 5.0);
            assert_eq!(value(seed, "randInt(5,5)"), 5.0);
        }
    }

    // `randInt` sorts its bounds, so the reversed spelling picks from the same
    // inclusive range instead of producing an empty or wrapped interval.
    #[test]
    fn rand_int_reversed_bounds_pick_from_the_same_range() {
        for seed in 0..8 {
            let forward = value(seed, "randInt(1,9)");
            let reversed = value(seed, "randInt(9,1)");
            assert_eq!(forward, reversed, "seed {seed}");
            assert!(
                forward.fract() == 0.0 && (1.0..=9.0).contains(&forward),
                "seed {seed}: {forward}"
            );
        }
    }

    // The probability extremes are exact: no draw may fall outside them.
    #[test]
    fn chance_extremes_are_constant() {
        let mut trues = 0;
        let mut falses = 0;
        for seed in 0..40 {
            if flag(&params(&program(seed, "noise(ridges:chance(0))")), "ridges") {
                trues += 1;
            }
            if !flag(
                &params(&program(seed, "noise(ridges:chance(p:1))")),
                "ridges",
            ) {
                falses += 1;
            }
        }
        assert_eq!((trues, falses), (0, 0), "p:0 drew true, p:1 drew false");
    }

    #[test]
    fn non_finite_arguments_are_rejected() {
        assert_eq!(
            error(&program(4, "noise(hueRotation:rand(1/0,5))")),
            "S012: rand() requires finite arguments"
        );
        assert_eq!(
            error(&program(4, "noise(hueRotation:rand(5,1/0))")),
            "S012: rand() requires finite arguments"
        );
        assert_eq!(
            error(&program(4, "noise(hueRotation:randInt(1,1/0))")),
            "S012: randInt() requires finite arguments"
        );
        assert_eq!(
            error(&program(4, "noise(hueRotation:randColor(h:1/0))")),
            "S012: randColor() requires finite arguments"
        );
    }

    #[test]
    fn bounds_and_arity_diagnostics_are_specific() {
        let cases = [
            (
                "rand(1)",
                "S012: rand(min, max) requires both bounds or neither",
            ),
            (
                "rand(min:1)",
                "S012: rand(min, max) requires both bounds or neither",
            ),
            ("rand(1,2,3,4)", "S012: rand() takes at most 2 arguments"),
            (
                "randInt(1)",
                "S012: randInt(min, max) requires exactly 2 arguments",
            ),
            (
                "randInt()",
                "S012: randInt(min, max) requires exactly 2 arguments",
            ),
            (
                "randInt(1.5,3)",
                "S012: randInt(min, max) requires whole-number bounds",
            ),
            (
                "randInt(1,4294967296)",
                "S012: randInt(min, max) bounds must be from -2147483648 to 2147483647",
            ),
            (
                "randInt(-2147483649,0)",
                "S012: randInt(min, max) bounds must be from -2147483648 to 2147483647",
            ),
            ("rand(nope:1)", "S012: rand() has no argument 'nope'"),
            (
                "chance(p:-0.01)",
                "S012: chance(p): the probability must be between 0 and 1",
            ),
            (
                "chance(p:1.01)",
                "S012: chance(p): the probability must be between 0 and 1",
            ),
            ("randColor(q:1)", "S012: randColor() has no argument 'q'"),
            (
                "randColor(v:1.5)",
                "S012: randColor(): s and v must be between 0 and 1",
            ),
        ];
        for (args, expected) in cases {
            assert_eq!(
                error(&program(4, &format!("noise(hueRotation:{args})"))),
                expected,
                "{args}"
            );
        }
    }

    // A pinned draw depends only on its key and the pin: the same call written
    // beside another one keeps its value, so pinning cannot shift a neighbour.
    #[test]
    fn pinned_draws_are_independent_of_their_neighbours() {
        let alone = number(
            &params(&program(4, "noise(scaleY:rand(1,10,seed:8))")),
            "scaleY",
        );
        let pair = params(&program(
            4,
            "noise(scaleX:rand(1,10,seed:8),scaleY:rand(1,10,seed:8))",
        ));
        assert_eq!(number(&pair, "scaleX"), alone);
        assert_eq!(number(&pair, "scaleY"), alone);
    }

    // The last `seed:` wins, matching how the other repeated arguments resolve.
    #[test]
    fn the_last_seed_pin_wins() {
        let repeated = "rand(1,10,seed:1,seed:2)";
        assert_eq!(value(4, repeated), value(4, "rand(1,10,seed:2)"));
        assert_ne!(value(4, repeated), value(4, "rand(1,10,seed:1)"));
    }

    // The pin is validated for every random call that accepts one, and the
    // message names the call that was written.
    #[test]
    fn seed_pins_are_validated_per_call() {
        for call in ["randInt(1,2,seed:-1)", "chance(0.5,seed:1.5)"] {
            assert_eq!(
                error(&program(4, &format!("noise(scaleX:{call})"))),
                format!(
                    "S012: {}(seed:) must be a whole number from 0 to 4294967295",
                    call.split('(').next().unwrap()
                ),
                "{call}"
            );
        }
        assert_eq!(
            error(&program(4, "noise(ridges:pick(1,2,seed:-1))")),
            "S012: pick(seed:) must be a whole number from 0 to 4294967295"
        );
    }

    // Compiling the same source twice draws the same values, and each argument
    // slot owns its draw, so a neighbour cannot move another value.
    #[test]
    fn seeded_compiles_repeat_and_each_slot_owns_its_draw() {
        let source = "search synth\nseed 4\nnoise(scaleY:rand(1,10),scaleX:rand(1,10)).write(o0)";
        let first = params(source);
        assert_eq!(first, params(source), "a repeated compile must not redraw");
        let rotated = number(
            &params(&program(
                4,
                "noise(scaleY:rand(1,10),hueRotation:rand(1,10))",
            )),
            "scaleY",
        );
        assert_eq!(
            number(&first, "scaleY"),
            rotated,
            "adding a later argument must not move an earlier draw"
        );
        assert_ne!(number(&first, "scaleX"), number(&first, "scaleY"));
        let shifted = number(
            &params(&program(5, "noise(scaleY:rand(1,10),scaleX:rand(1,10))")),
            "scaleY",
        );
        assert_ne!(
            shifted,
            number(&first, "scaleY"),
            "a different program seed must draw differently"
        );
    }

    // A seed pin may arrive through a binding and still behave as a literal pin.
    #[test]
    fn a_bound_seed_pin_matches_the_literal_pin() {
        let bound = number(
            &params(
                "search synth\nseed 4\nlet pin = 8\nnoise(scaleY:rand(1,10,seed:pin)).write(o0)",
            ),
            "scaleY",
        );
        assert_eq!(bound, value(4, "rand(1,10,seed:8)"));
    }

    #[test]
    fn seed_pins_outside_the_unsigned_range_are_rejected() {
        assert_eq!(
            error(&program(4, "noise(scaleX:rand(1,2,seed:4294967296))")),
            "S012: rand(seed:) must be a whole number from 0 to 4294967295"
        );
        // A pin that is not written as a number is reported the same way.
        assert_eq!(
            error(&program(4, "noise(scaleX:rand(1,2,seed:'x'))")),
            "S012: rand(seed:) must be a whole number from 0 to 4294967295"
        );
    }

    // A NaN bound is not finite, so it fails the same check as an infinite one.
    #[test]
    fn a_nan_bound_is_not_finite() {
        assert_eq!(
            error(&program(4, "noise(hueRotation:rand(0/0,5))")),
            "S012: rand() requires finite arguments"
        );
    }

    // Absolute values pin the seeded draw and the direction of the range
    // mapping: a changed hash or a mirrored `min + f * (max - min)` fails here.
    #[test]
    fn seeded_values_are_pinned_exactly() {
        let cases = [
            (0, "rand()", 0.144_248_664_379_119_87),
            (0, "rand(1,10)", 2.298_238_039_016_723_6),
            (0, "randInt(1,9)", 6.0),
            (1, "rand()", 0.772_093_772_888_183_6),
            (1, "rand(1,10)", 7.948_843_955_993_652),
            (1, "randInt(1,9)", 9.0),
            (2, "rand()", 0.271_499_156_951_904_3),
            (2, "rand(1,10)", 3.443_492_412_567_138_7),
            (2, "randInt(1,9)", 8.0),
        ];
        for (seed, args, expected) in cases {
            assert_eq!(value(seed, args), expected, "seed {seed}: {args}");
        }
        // A pin ignores the program seed but is still an absolute draw.
        assert_eq!(value(4, "rand(1,10,seed:8)"), 3.329_373_598_098_755);
        assert_eq!(value(4, "rand(1,10,seed:0)"), 9.802_852_630_615_234);
    }

    // Bounds share one draw, so the value is min + fraction * (max - min):
    // every seed's fraction maps to the same place in each interval, and
    // raising the minimum raises the value. The two absolute fractions below
    // keep this check honest on its own: a mirrored `max - f * (max - min)`
    // would agree with `rand()` about the shift but disagree with them here.
    #[test]
    fn float_bounds_map_the_fraction_from_min_to_max() {
        assert_eq!(
            value(0, "rand()"),
            0.144_248_664_379_119_87,
            "the reference fraction moved"
        );
        assert_eq!(value(3, "rand()"), 0.663_105_845_451_355);
        let mut distinct = std::collections::BTreeSet::new();
        for seed in 0..24 {
            let fraction = value(seed, "rand()");
            assert!((0.0..1.0).contains(&fraction), "seed {seed}: {fraction}");
            let mapped = value(seed, "rand(0,360)");
            let shifted = value(seed, "rand(100,200)");
            assert!(
                (mapped - 360.0 * fraction).abs() < 1e-2,
                "seed {seed}: {mapped} vs {fraction}"
            );
            assert!(
                (shifted - (100.0 + 100.0 * fraction)).abs() < 1e-2,
                "seed {seed}: {shifted} vs {fraction}"
            );
            distinct.insert(fraction.to_bits());
        }
        assert_eq!(distinct.len(), 24, "each seed must draw its own fraction");
    }

    // Raising only the minimum must raise the value, and raising only the
    // maximum must raise it too: the fraction is applied from min towards max.
    #[test]
    fn wider_bounds_move_the_value_towards_max() {
        for seed in 0..12 {
            let base = value(seed, "rand(0,100)");
            let higher_min = value(seed, "rand(50,100)");
            let higher_max = value(seed, "rand(0,200)");
            assert!(higher_min > base, "seed {seed}: {higher_min} !> {base}");
            assert!(higher_max > base, "seed {seed}: {higher_max} !> {base}");
            assert!(
                higher_min <= 100.0 && higher_max <= 200.0,
                "seed {seed}: {higher_min}, {higher_max}"
            );
        }
    }

    // A binding that shadows a random name owns it: calling it must not fall
    // through to the built-in draw.
    #[test]
    fn a_shadowing_binding_cannot_be_called() {
        assert_eq!(
            error("search synth\nseed 4\nlet rand = 1\nnoise(scaleX:rand(0,1)).write(o0)"),
            "S012: 'rand' is a variable here and cannot be called"
        );
        assert_eq!(
            error("search synth\nseed 4\nlet chance = 1\nnoise(ridges:chance(0.5)).write(o0)"),
            "S012: 'chance' is a variable here and cannot be called"
        );
    }
}
