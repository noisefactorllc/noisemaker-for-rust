//! Canonical W26 `echo()` and `iterate(echo:)` shapes in the 2.x DSL: the
//! named parameters, the array and string values, and the trailing positional
//! subject call (`mesh("sphere")`) that follows the named list.
//!
//! Upstream keeps that subject as the last argument of the same call, so the
//! parser records `arg_mode: "mixed"` there. Every other effect keeps the
//! plain rule that a positional value after a named one is refused.
use crate::dsl::{
    DslCall, DslChainElement, DslProgram, DslValue, compile_dsl, parse_dsl, unparse_dsl,
};

const ECHO_FULL: &str = "echo(copies: 6, step: 0.05, boundary: \"wrap\", \
order: \"oldestFirst\", curve: \"easeOut\", opacity: [1, 0.1], scale: [1, 0.5], \
mesh(\"sphere\"))";
const ECHO_SPAN: &str = "echo(copies: 4, span: 0.2, boundary: \"clamp\", mesh(\"box\"))";

fn program(body: &str) -> String {
    format!("search synth\n{body}\nrender(o0)\n")
}

fn ast(body: &str) -> DslProgram {
    parse_dsl(&program(body), "echo.dsl").unwrap_or_else(|error| panic!("{body}: {error}"))
}

// The first call of the first chain, which every body below opens with.
fn first_call(body: &str) -> DslCall {
    match ast(body).chains[0].calls.first() {
        Some(DslChainElement::Call(call)) => call.clone(),
        other => panic!("{body}: first element is not a call: {other:?}"),
    }
}

// A named argument's value, so an argument's slot is not what is asserted.
fn arg<'a>(call: &'a DslCall, name: &str) -> &'a DslValue {
    call.args
        .iter()
        .find(|argument| argument.name.as_deref() == Some(name))
        .map(|argument| &argument.value)
        .unwrap_or_else(|| panic!("{}() has no `{name}:` argument: {call:?}", call.name))
}

fn number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(number) => *number,
        other => panic!("expected a number, got {other:?}"),
    }
}

fn numbers(value: &DslValue) -> Vec<f64> {
    match value {
        DslValue::Array { values, .. } => values.iter().map(number).collect(),
        other => panic!("expected an array, got {other:?}"),
    }
}

fn string(value: &DslValue) -> &str {
    match value {
        DslValue::String(text) => text,
        other => panic!("expected a string, got {other:?}"),
    }
}

fn single_call(value: &DslValue) -> &DslCall {
    match value {
        DslValue::Chain(chain) => match chain.calls.as_slice() {
            [DslChainElement::Call(call)] => call,
            other => panic!("chain is not a single call: {other:?}"),
        },
        other => panic!("value is not a chain: {other:?}"),
    }
}

#[test]
fn echo_2x_full_oracle_shape_keeps_every_named_parameter() {
    let call = first_call(ECHO_FULL);
    assert_eq!(call.name, "echo");
    // The subject is the trailing argument, so it is the one unnamed slot.
    let names = call
        .args
        .iter()
        .map(|argument| argument.name.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            Some("copies"),
            Some("step"),
            Some("boundary"),
            Some("order"),
            Some("curve"),
            Some("opacity"),
            Some("scale"),
            None
        ],
        "the subject call is the only unnamed argument"
    );
    assert_eq!(number(arg(&call, "copies")), 6.0);
    assert_eq!(number(arg(&call, "step")), 0.05);
    assert_eq!(string(arg(&call, "boundary")), "wrap");
    // Quoted enum spellings keep their case: `oldestFirst` is not folded.
    assert_eq!(string(arg(&call, "order")), "oldestFirst");
    assert_eq!(string(arg(&call, "curve")), "easeOut");
    assert_eq!(numbers(arg(&call, "opacity")), vec![1.0, 0.1]);
    assert_eq!(numbers(arg(&call, "scale")), vec![1.0, 0.5]);
    let subject = single_call(&call.args[7].value);
    assert_eq!(subject.name, "mesh");
    assert_eq!(subject.args.len(), 1);
    assert_eq!(subject.args[0].name, None);
    assert_eq!(subject.args[0].value, DslValue::String("sphere".into()));
}

#[test]
fn echo_2x_span_form_keeps_its_four_slots() {
    // `span` and `step` are alternative durations; the span form names neither
    // `step` nor `order`/`curve`, and the parser does not invent them.
    let call = first_call(ECHO_SPAN);
    assert_eq!(call.args.len(), 4);
    assert_eq!(number(arg(&call, "copies")), 4.0);
    assert_eq!(number(arg(&call, "span")), 0.2);
    assert_eq!(string(arg(&call, "boundary")), "clamp");
    assert!(call.args.iter().all(|argument| {
        argument.name.as_deref() != Some("step") && argument.name.as_deref() != Some("curve")
    }));
}

#[test]
fn echo_2x_subject_follows_a_named_list_and_reprints() {
    // The subject is what made this form fail before: a positional call after a
    // named value. It parses, it stays the last argument, and the reprint of the
    // whole program reads back as the same program.
    for body in [
        ECHO_FULL.to_string(),
        ECHO_SPAN.to_string(),
        "scene(echo(copies: 4, span: 0.2, boundary: \"clamp\", mesh(\"box\"))).write(o0)"
            .to_string(),
    ] {
        let parsed = ast(&body);
        let text = unparse_dsl(&parsed);
        assert!(text.contains("mesh("), "{body} reprints as:\n{text}");
        let reparsed = parse_dsl(&text, "echo.dsl").expect("reprint parses");
        assert_eq!(unparse_dsl(&reparsed), text, "{body} is stable");
    }
}

#[test]
fn echo_2x_named_list_still_refuses_a_later_scalar() {
    // Only a call value can be the subject. A bare number after the named list
    // is the same conflict as before this change, at the same token.
    let error = parse_dsl(&program("echo(copies: 2, 4)"), "echo.dsl").expect_err("trailing 4");
    assert_eq!(error.message, "Cannot mix positional and named arguments");
    // Column 17 is the `4` itself, so the report names the value that broke the
    // named list rather than the call or the first argument.
    assert_eq!((error.line, error.column), (2, 17), "{error}");

    // A leading positional subject with named parameters is refused too, so the
    // exception does not turn `echo` into a free-form mixed list.
    let leading = parse_dsl(&program("echo(mesh(\"box\"), copies: 2)"), "echo.dsl")
        .expect_err("subject first");
    assert_eq!(leading.message, "Cannot mix positional and named arguments");
}

#[test]
fn iterate_echo_2x_binder_keeps_its_count_and_its_body() {
    // `iterate(echo: 3, ...)` names the binder and keeps the iterated body in
    // the same call, so the count stays a number and the body stays a chain.
    let call = first_call("iterate(echo: 3, noise(scaleX: 2))");
    assert_eq!(call.name, "iterate");
    assert_eq!(number(arg(&call, "echo")), 3.0);
    let body = call.args.last().expect("the iterated body").value.clone();
    assert_eq!(
        call.args.last().and_then(|argument| argument.name.clone()),
        None
    );
    let inner = single_call(&body);
    assert_eq!(inner.name, "noise");
    assert_eq!(number(arg(inner, "scaleX")), 2.0);

    // The count alone is a complete call, named or positional.
    assert_eq!(number(arg(&first_call("iterate(echo: 3)"), "echo")), 3.0);
    let positional = first_call("iterate(3)");
    assert_eq!(positional.arg_mode.as_deref(), Some("positional"));
    assert_eq!(positional.args.len(), 1);

    // Chained after a subject, the binder keeps its own argument list.
    let chained = ast("mesh(\"sphere\").iterate(echo: 3)");
    let names = chained.chains[0]
        .calls
        .iter()
        .map(|element| match element {
            DslChainElement::Call(call) => call.name.clone(),
            other => panic!("not a call: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(names, ["mesh", "iterate"]);
    let DslChainElement::Call(binder) = &chained.chains[0].calls[1] else {
        panic!("second element is not a call");
    };
    assert_eq!(number(arg(binder, "echo")), 3.0);
}

#[test]
fn echo_2x_subject_form_is_recorded_as_a_mixed_list() {
    // The trailing subject is the one unnamed slot, so the list is `mixed` --
    // the record of the exception rather than a silent positional argument.
    for body in [ECHO_FULL, ECHO_SPAN] {
        let call = first_call(body);
        assert_eq!(call.arg_mode.as_deref(), Some("mixed"), "{body}");
        assert_eq!(
            call.args
                .last()
                .and_then(|argument| argument.name.as_deref()),
            None,
            "{body}"
        );
    }
    // A count-only binder keeps the plain named form.
    assert_eq!(
        first_call("iterate(echo: 3)").arg_mode.as_deref(),
        Some("named")
    );
}

#[test]
fn echo_2x_trailing_subject_is_scoped_to_echo_and_iterate() {
    // The relaxation belongs to the two scene names that keep a subject, not to
    // the argument-list rule, so every catalog effect still refuses a trailing
    // call after its named parameters instead of quietly becoming a mixed list.
    // Each shape below parses to `arg_mode: "mixed"` if the exception leaks, and
    // a compiler that branches on `named` else positional (compile_oscillator,
    // read3d_references, merge_args) would then read the named values by slot.
    for body in [
        "noise(scaleX: 2, grain(amount: 1))",
        "osc(speed: 1, noise(scaleX: 1))",
        "noise(scaleX: 2, blur())",
    ] {
        let error = parse_dsl(&program(body), "scoped.dsl").expect_err(body);
        assert_eq!(
            error.message, "Cannot mix positional and named arguments",
            "{body} must not inherit echo's trailing subject"
        );
    }
    // The exception is one trailing call, not free-form mixing: a call in the
    // middle, a call before the named list, and a call after the subject all
    // still fail for `echo` itself.
    for body in [
        "echo(mesh(\"box\"), copies: 2)",
        "echo(copies: 2, mesh(\"box\"), step: 1)",
        "echo(copies: 2, mesh(\"box\"), mesh(\"plane\"))",
        "iterate(noise(scaleX: 2), echo: 3)",
    ] {
        let error = parse_dsl(&program(body), "scoped.dsl").expect_err(body);
        assert_eq!(
            error.message, "Cannot mix positional and named arguments",
            "{body}"
        );
    }
}

#[test]
fn echo_2x_scene_names_are_outside_the_builtin_effect_catalog() {
    // `echo`, `iterate` and `mesh` are scene-layer names: they are not entries
    // of the built-in effect catalog, so `compile_dsl` stops at the name
    // lookup. That is the boundary these parse tests stop at, and it is why the
    // subject call cannot be checked through a compiled plan.
    let error =
        compile_dsl(&program("echo(copies: 2)"), "echo.dsl").expect_err("not a catalog name");
    assert_eq!(
        error.message,
        "Unknown effect \"echo\" in search namespaces synth"
    );
    // Arguments resolve before the outer name, so the nested subject is the
    // first name the catalog rejects in the full oracle shape.
    let nested = compile_dsl(&program(ECHO_SPAN), "echo.dsl").expect_err("no mesh either");
    assert_eq!(
        nested.message,
        "Unknown effect \"mesh\" in search namespaces synth"
    );
}
