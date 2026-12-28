//! 2.x DSL reserved/prototype-like names: `__proto__`, `constructor`,
//! `toString`, `prototype` and `hasOwnProperty` are ordinary identifiers. Each
//! shape below is compiled twice — once with such a name and once with a plain
//! control name of the same grammar shape — and both must reach the identical
//! outcome (the name erased from the message), so a binding, part, parameter or
//! lookup never collides with a prototype key or panics.

use noisemaker_cpu::dsl::{compile_dsl, parse_dsl, unparse_dsl};

const RESERVED: [&str; 5] = [
    "__proto__",
    "constructor",
    "toString",
    "prototype",
    "hasOwnProperty",
];

/// Control name with the same grammar shape but not a prototype-like spelling.
/// `__proto__` starts with '_', so its control does too (the `_` rule is
/// grammar, not a prototype-name rule).
fn control_for(name: &str) -> &'static str {
    if name.starts_with('_') {
        "_plain_control"
    } else {
        "plain_control"
    }
}

/// Diagnostics of a successful compile, else the error message.
fn outcome(source: &str) -> Result<Vec<String>, String> {
    compile_dsl(source, "reserved_isolation")
        .map(|plan| plan.diagnostics.iter().map(|d| d.code.clone()).collect())
        .map_err(|error| error.message)
}

fn shapes(name: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "let-number",
            format!(
                "search synth\nseed 3\nlet {name} = 1.5\nnoise(scaleX: {name}).write(o0)\nrender(o0)"
            ),
        ),
        (
            "let-effect-alias",
            format!("search synth\nseed 3\nlet {name} = perlin\n{name}().write(o0)\nrender(o0)"),
        ),
        (
            "part-name",
            format!(
                "search synth\nseed 3\npart {name} {{\nnoise(scaleX: 1)\n}}\nuse({name}).write(o0)\nrender(o0)"
            ),
        ),
        (
            "part-let",
            format!(
                "search synth\nseed 3\npart p {{\nlet {name} = 1.5\nnoise(scaleX: {name})\n}}\nuse(p).write(o0)\nrender(o0)"
            ),
        ),
        (
            "unknown-effect",
            format!("search synth\nseed 3\n{name}().write(o0)\nrender(o0)"),
        ),
        (
            "unknown-parameter",
            format!("search synth\nseed 3\nnoise({name}: 1).write(o0)\nrender(o0)"),
        ),
    ]
}

#[test]
fn reserved_identifier_isolation_names_match_a_plain_control_name_in_every_shape() {
    for name in RESERVED {
        let control = control_for(name);
        // Erase the name so a reserved spelling and its control compare equal.
        let erase = |message: &str| message.replace(name, "<name>").replace(control, "<name>");
        let control_shapes = shapes(control);
        for (index, (label, source)) in shapes(name).into_iter().enumerate() {
            let want = outcome(&control_shapes[index].1);
            let got = outcome(&source);
            assert_eq!(
                got.as_ref().map_err(|m| erase(m)),
                want.as_ref().map_err(|m| erase(m)),
                "{label}/{name}: reserved name diverged"
            );
            if label.starts_with("unknown-") {
                let message = got.expect_err("unknown lookup must fail");
                assert!(
                    message.contains(name),
                    "{label}/{name}: error must name the lookup: {message}"
                );
            }
        }
    }
}

#[test]
fn reserved_identifier_isolation_surface_positions_are_grammar_only() {
    // A bare identifier in a surface position is rejected by the position
    // grammar, so the message is the surface-reference contract itself and
    // never names the identifier as unknown, reserved or prototype-like.
    const WRITE_SURFACE: &str = "write(surface) requires a surface reference o0 through o7";
    for name in RESERVED {
        let control = control_for(name);
        // `write()` takes `oN` only, so a bare name is rejected there for every
        // spelling, and never as an unknown name.
        let write = compile_dsl(
            &format!("search synth\nseed 3\nnoise().write({name})\nrender(o0)"),
            "reserved_isolation",
        )
        .expect_err("write(name) is outside the oN grammar");
        assert_eq!(write.message, WRITE_SURFACE, "{name}: {write}");
        let write_control = compile_dsl(
            &format!("search synth\nseed 3\nnoise().write({control})\nrender(o0)"),
            "reserved_isolation",
        )
        .expect_err("write(control) is outside the oN grammar");
        assert_eq!(
            write_control.message, write.message,
            "{name}: reserved name must fail exactly like the control {control}"
        );
        // `render()` takes `oN` only.
        let render = compile_dsl(
            &format!("search synth\nseed 3\nnoise().write(o0)\nrender({name})"),
            "reserved_isolation",
        )
        .expect_err("render(name) is outside the oN grammar");
        assert_eq!(render.message, "Expected surface reference", "{name}");
        let render_control = compile_dsl(
            &format!("search synth\nseed 3\nnoise().write(o0)\nrender({control})"),
            "reserved_isolation",
        )
        .expect_err("render(control) is outside the oN grammar");
        assert_eq!(
            render_control.message, render.message,
            "{name}: reserved name must fail exactly like the control {control}"
        );
    }
}

#[test]
fn reserved_identifier_isolation_parts_and_lets_coexist_without_collision() {
    // Parts are declared side by side, then their reserved names are rebound as
    // lets and used as parameter values: a prototype-keyed symbol table would
    // report S012 here.
    let mut source = String::from("search synth\nseed 3\n");
    for name in RESERVED {
        source.push_str(&format!("part {name} {{\nnoise(scaleX: 1.5)\n}}\n"));
    }
    for name in RESERVED.iter().filter(|name| !name.starts_with('_')) {
        source.push_str(&format!("let {name} = 0.5\n"));
    }
    source.push_str("use(prototype).write(o0)\n");
    for name in RESERVED.iter().filter(|name| !name.starts_with('_')) {
        source.push_str(&format!("noise(scaleX: {name}).write(o0)\n"));
    }
    source.push_str("render(o0)\n");
    let plan = compile_dsl(&source, "reserved_isolation").expect("all names bind at once");
    assert!(
        plan.diagnostics.iter().all(|d| d.code != "S012"),
        "a reserved name collided: {:?}",
        plan.diagnostics
    );
}

#[test]
fn reserved_identifier_isolation_part_names_stay_distinct_from_their_own_bindings() {
    for name in RESERVED {
        let source = format!(
            "search synth\nseed 3\npart {name} {{\nnoise(scaleX: 1.5)\n}}\n\
             let {name} = 1.5\nuse({name}).write(o0)\nnoise(scaleX: {name}).write(o0)\nrender(o0)"
        );
        let plan = compile_dsl(&source, "reserved_isolation")
            .unwrap_or_else(|error| panic!("part and let named {name}: {error}"));
        assert!(
            plan.diagnostics.iter().all(|d| d.code != "S012"),
            "part {name} was reported missing: {:?}",
            plan.diagnostics
        );
    }
}

#[test]
fn reserved_identifier_isolation_element_ids_key_their_own_elements() {
    // `_id` takes a leading letter, so `__proto__` is outside that grammar and
    // is covered by the S001 assertion below.
    for name in RESERVED.iter().filter(|name| !name.starts_with('_')) {
        let source = format!(
            "search synth, points, render\nseed 3\n\
             noise().pointsEmit(_id: \"{name}\").pointsRender().write(o0)\nrender(o0)"
        );
        let plan = compile_dsl(&source, "reserved_isolation")
            .unwrap_or_else(|error| panic!("_id \"{name}\": {error}"));
        assert_eq!(
            plan.element_keys.keys().cloned().collect::<Vec<_>>(),
            vec![(*name).to_string()],
            "_id \"{name}\" must key its own element"
        );
    }
    let all = "search synth, points, render\nseed 3\nnoise()\
               .pointsEmit(_id: \"constructor\").pointsEmit(_id: \"toString\")\
               .pointsEmit(_id: \"prototype\").pointsEmit(_id: \"hasOwnProperty\")\
               .pointsRender().write(o0)\nrender(o0)";
    let plan = compile_dsl(all, "reserved_isolation").expect("four reserved ids coexist");
    assert_eq!(
        plan.element_keys.keys().cloned().collect::<Vec<_>>(),
        vec![
            "constructor".to_string(),
            "hasOwnProperty".to_string(),
            "prototype".to_string(),
            "toString".to_string()
        ],
        "reserved ids must not overwrite each other"
    );
    // A leading underscore is what S001 rejects, not the prototype-like spelling.
    let control = compile_dsl(
        "search synth, points, render\nseed 3\n\
         noise().pointsEmit(_id: \"_control\").pointsRender().write(o0)\nrender(o0)",
        "reserved_isolation",
    )
    .expect_err("leading underscore is outside the _id grammar");
    assert!(control.message.starts_with("S001"), "{control}");
}

#[test]
fn reserved_identifier_isolation_let_bindings_round_trip_without_name_rewriting() {
    for name in RESERVED {
        let source = format!(
            "search synth\nseed 3\nlet {name} = 1.5\nnoise(scaleX: {name}).write(o0)\nrender(o0)\n"
        );
        let program = parse_dsl(&source, "reserved_isolation").expect("parses");
        assert_eq!(program.bindings[0].name, name, "let binding kept its name");
        assert_eq!(
            unparse_dsl(&program),
            source,
            "unparse must not rewrite {name}"
        );
    }
}
