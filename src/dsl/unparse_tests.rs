// Regression coverage for the upstream `lang/unparser.js` defect where an
// effect-binding arrow function was serialized by its `kind` and printed as the
// literal text `[object Object]`, which no longer parses.
#[cfg(test)]
mod tests {
    use crate::dsl::{parse_dsl, unparse_dsl, Location};
    use crate::{compile_dsl, DslDiagnostic, DslProgram};

    // Arrow-function effect bindings: positional and named arguments, a
    // `Math.*` call, an arrow inside a `vec3`, an arrow-only chain, a
    // `subchain` block, and the scalar arithmetic the parser keeps for them.
    const ARROW_BINDINGS: &str = "search synth, filter, mixer
shaders 1
seed 7
noise(scaleX: () => time * 2 + 1, loopScale: () => Math.sin(time))
  .adjust(brightness: () => 0.5)
  .rotate(rotation: () => time * 0.5)
  .write(o0)
solid(color: vec3(() => time, 10, 20))
  .adjust(contrast: () => frame % 2)
  .blendMode(tex: o0, mix: () => state.frame)
  .write(o1)
";

    // The unparser prints no locations, so two texts for the same program
    // compare equal only through it.
    fn normalized(program: &DslProgram) -> String {
        unparse_dsl(program)
    }

    fn without_locations(diagnostics: &[DslDiagnostic]) -> Vec<DslDiagnostic> {
        diagnostics
            .iter()
            .map(|diagnostic| DslDiagnostic {
                loc: Location {
                    source_name: String::new(),
                    line: 0,
                    column: 0,
                    index: 0,
                },
                ..diagnostic.clone()
            })
            .collect()
    }

    // Parses `source`, unparses it, and checks that the text parses and compiles
    // back to the same program, the same diagnostics, and the same plan.
    fn round_trip(source: &str) -> String {
        let parsed = parse_dsl(source, "arrows").expect("the fixture parses");
        let text = unparse_dsl(&parsed);
        assert!(!text.contains("[object Object]"), "unparsed text:\n{text}");
        let reparsed = parse_dsl(&text, "unparsed").expect("the unparsed text parses");
        assert_eq!(
            normalized(&parsed),
            normalized(&reparsed),
            "the unparsed text parses back to the same program:\n{text}"
        );
        assert_eq!(
            unparse_dsl(&reparsed),
            text,
            "unparsing is stable after one round trip"
        );
        let first = compile_dsl(source, "arrows").expect("the fixture compiles");
        let second = compile_dsl(&text, "unparsed").expect("the unparsed text compiles");
        assert_eq!(
            without_locations(&first.diagnostics),
            without_locations(&second.diagnostics),
            "unparsed text:\n{text}"
        );
        assert_eq!(
            first.control_flow, second.control_flow,
            "unparsed text:\n{text}"
        );
        assert_eq!(
            first.element_keys, second.element_keys,
            "unparsed text:\n{text}"
        );
        assert_eq!(first.render_surface, second.render_surface, "{text}");
        assert_eq!(first.media_steps.len(), second.media_steps.len(), "{text}");
        assert_eq!(
            normalized(&first.ast),
            normalized(&second.ast),
            "the compiled plan keeps the same program:\n{text}"
        );
        text
    }

    #[test]
    fn unparser_arrow_binding_writes_dsl_source_not_an_object() {
        let parsed = parse_dsl(ARROW_BINDINGS, "arrows").expect("the fixture parses");
        let text = unparse_dsl(&parsed);
        assert!(!text.contains("[object Object]"), "unparsed text:\n{text}");
        assert!(
            text.contains("scaleX: () => ((time * 2.0) + 1.0)"),
            "unparsed text:\n{text}"
        );
        assert!(text.contains("loopScale: () => Math.sin(time)"), "{text}");
        assert!(text.contains("brightness: () => 0.5"), "{text}");
        assert!(text.contains("rotation: () => (time * 0.5)"), "{text}");
        assert!(text.contains("contrast: () => (frame % 2.0)"), "{text}");
        assert!(text.contains("mix: () => state.frame"), "{text}");
        assert!(
            text.contains("solid(color: vec3(() => time, 10.0, 20.0))"),
            "{text}"
        );
        let reparsed = parse_dsl(&text, "unparsed").expect("the unparsed text parses");
        assert_eq!(normalized(&parsed), normalized(&reparsed));
        compile_dsl(&text, "unparsed").expect("the unparsed text compiles");
    }

    #[test]
    fn unparser_arrow_binding_round_trips_the_same_program_and_diagnostics() {
        let text = round_trip(ARROW_BINDINGS);
        assert!(text.contains("() => "), "unparsed text:\n{text}");
        // The out-of-range `solid` color is reported against the fixture and
        // against its unparsed text alike.
        let plan = compile_dsl(ARROW_BINDINGS, "arrows").expect("the fixture compiles");
        assert!(
            plan.diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("out of range")),
            "the fixture must carry a diagnostic to compare: {:?}",
            plan.diagnostics
        );
    }

    #[test]
    fn unparser_arrow_binding_keeps_grouping_inside_and_outside_an_arrow() {
        // `parse_value_expression` is precedence-driven, so a parenthesized
        // operand has to be re-parenthesized: `(1 - 2) * 3` must not read back
        // as `1 - (2 * 3)`.
        let source = "search synth\nnoise(scaleX: (1 - 2) * 3, loopScale: () => (1 - 2) * 3, \
                      hueRotation: () => -(1 + 2), speed: -2)\n  .write(o0)\n";
        let text = round_trip(source);
        assert!(
            text.contains("scaleX: ((1.0 - 2.0) * 3.0)"),
            "unparsed text:\n{text}"
        );
        assert!(
            text.contains("loopScale: () => ((1.0 - 2.0) * 3.0)"),
            "unparsed text:\n{text}"
        );
        assert!(
            text.contains("hueRotation: () => -(1.0 + 2.0)"),
            "unparsed text:\n{text}"
        );
        assert!(text.contains("speed: -2.0"), "unparsed text:\n{text}");
    }

    #[test]
    fn unparser_arrow_binding_round_trips_let_bound_and_parts() {
        let source = "search synth, filter
seed 7
part swirl {
  let phase = () => time * 0.5
  noise(scaleX: phase)
    .adjust(contrast: () => phase * 2)
}
use(swirl).write(o0)
noise(scaleX: () => time).subchain(name: \"s\") { .adjust(contrast: () => frame / 4) }
  .write(o1)
";
        let text = round_trip(source);
        assert!(
            text.contains("let phase = () => (time * 0.5)"),
            "unparsed text:\n{text}"
        );
        assert!(
            text.contains(".adjust(contrast: () => (phase * 2.0))"),
            "unparsed text:\n{text}"
        );
        // A `subchain` body is printed dot-prefixed, so the arrow inside it is
        // read back as a chain element rather than as an untokenized value.
        assert!(
            text.contains("subchain(name: \"s\") {\n  .adjust(contrast: () => (frame / 4.0))\n}"),
            "unparsed text:\n{text}"
        );
    }
}
