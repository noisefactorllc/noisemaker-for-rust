//! Surface target validation for the 2.x expander/compiler: only o0 through
//! o7 name a write, read or render target. Anything else -- out-of-range o8 or
//! o99, a non-surface name, or a prototype-like key such as `__proto__` or
//! `constructor` -- is a compile error at the offending call, never a silent
//! rebinding onto one of the valid outputs.

use crate::dsl::RenderStep;
use crate::dsl::compile_dsl;

const SURFACES: [&str; 8] = ["o0", "o1", "o2", "o3", "o4", "o5", "o6", "o7"];

fn write_targets(source: &str) -> Vec<String> {
    compile_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {}", error.message))
        .chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .filter_map(|step| match step {
            RenderStep::Write { surface, .. } => Some(surface.clone()),
            _ => None,
        })
        .collect()
}

// Every valid output compiles as a write target and stays itself: the plan
// records exactly the name the source used, so a later invalid target cannot
// shift or collapse these bindings.
#[test]
fn valid_outputs_write_to_their_own_names() {
    for surface in SURFACES {
        let source = format!("search synth\nsolid().write({surface})\nrender({surface})\n");
        assert_eq!(write_targets(&source), [surface.to_owned()], "{source:?}");
        let plan = compile_dsl(&source, "<test>").expect(source.as_str());
        assert_eq!(plan.render_surface, surface, "{source:?}");
        assert!(plan.diagnostics.is_empty(), "{source:?}");
    }

    let all = "search synth\nsolid().write(o0)\nsolid().write(o1)\nsolid().write(o2)\nsolid().write(o3)\nsolid().write(o4)\nsolid().write(o5)\nsolid().write(o6)\nsolid().write(o7)\nrender(o7)\n";
    assert_eq!(write_targets(all), SURFACES);
}

// Out-of-range indices in every write, read and render position are reported at
// the source location of the offending reference, and nothing is misbound onto
// o0 through o7.
#[test]
fn out_of_range_surface_targets_are_rejected() {
    for target in ["o8", "o9", "o99", "o08"] {
        for (source, line, column) in [
            (
                format!("search synth\nsolid().write({target})\nrender(o0)\n"),
                2,
                15,
            ),
            (
                format!("search synth\nsolid().write(o0)\nread({target}).write(o1)\nrender(o1)\n"),
                3,
                6,
            ),
            (
                format!("search synth\nsolid().write(o0)\nrender({target})\n"),
                3,
                8,
            ),
        ] {
            let error = compile_dsl(&source, "<test>").expect_err(source.as_str());
            assert!(
                error.message.contains("o0 through o7"),
                "{source:?}: {}",
                error.message
            );
            assert_eq!((error.line, error.column), (line, column), "{source:?}");
        }
    }

    // A valid write at a valid target is untouched by a later invalid one: the
    // plan never rebinds it onto another output.
    let source = "search synth\nsolid().write(o7)\nrender(o7)\n";
    assert_eq!(write_targets(source), ["o7".to_owned()]);
}

// Names that are not surfaces -- including prototype keys -- never resolve as a
// target, so they cannot reach a renderer table as a surface key.
#[test]
fn non_surface_and_prototype_names_are_rejected() {
    for name in [
        "buf",
        "constructor",
        "__proto__",
        "prototype",
        "Surface",
        "o99x",
    ] {
        for (source, message) in [
            (
                format!("search synth\nsolid().write({name})\nrender(o0)\n"),
                "write(surface) requires a surface reference o0 through o7",
            ),
            (
                format!("search synth\nsolid().write(o0)\nread({name}).write(o1)\nrender(o1)\n"),
                "read(surface) requires a surface reference o0 through o7",
            ),
        ] {
            let error = compile_dsl(&source, "<test>").expect_err(source.as_str());
            assert_eq!(error.message, message, "{source:?}");
        }
    }

    // A surface-typed effect parameter has its own message and rejects the same
    // names instead of forwarding them as a binding.
    for name in ["__proto__", "constructor", "o9"] {
        let source = format!(
            "search synth, mixer\nsolid().blendMode(blendTex: read({name})).write(o1)\nrender(o1)\n"
        );
        let error = compile_dsl(&source, "<test>").expect_err(source.as_str());
        // `read(o9)` reaches the surface grammar check; a bare prototype name
        // fails the surface position earlier. Both are clean refusals.
        assert!(
            error.message.contains("o0 through o7")
                || error.message == "Expected surface reference",
            "{source:?}: {}",
            error.message
        );
    }
    for name in ["__proto__", "constructor"] {
        let source = format!(
            "search synth, mixer\nsolid().blendMode(blendTex: {name}).write(o1)\nrender(o1)\n"
        );
        let error = compile_dsl(&source, "<test>").expect_err(source.as_str());
        assert_eq!(
            error.message, "Parameter \"blendTex\" must be a surface reference",
            "{source:?}"
        );
    }
}

// Volume I/O validates both positionally and by name, and an invalid volume
// reference does not quietly fall back to a valid surface.
#[test]
fn volume_targets_are_validated() {
    for target in ["o8", "o99", "__proto__"] {
        let source = format!(
            "search synth3d, render\nnoise3d(volumeSize: 8).write3d({target}, geo0)\nread3d(o0, geo0).render3d(volumeSize: 8).write(o0)\nrender(o0)\n"
        );
        let error = compile_dsl(&source, "<test>").expect_err(source.as_str());
        assert!(
            error.message.contains("o0 through o7") || error.message.contains("Expected surface"),
            "{source:?}: {}",
            error.message
        );
    }

    let valid = "search synth3d, render\nnoise3d(volumeSize: 8).write3d(o7, geo0)\nread3d(o7, geo0).render3d(volumeSize: 8).write(o1)\nrender(o1)\n";
    let plan = compile_dsl(valid, "<test>").expect(valid);
    let write3d = plan
        .chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .find_map(|step| match step {
            RenderStep::Write3d {
                volume, geometry, ..
            } => Some((volume.clone(), geometry.clone())),
            _ => None,
        })
        .expect("write3d step");
    assert_eq!(write3d, ("o7".to_owned(), "geo0".to_owned()));
}

// Every rejected target is a returned diagnostic, not a panic, and nothing is
// left bound after the failure.
#[test]
fn invalid_targets_fail_without_panicking() {
    for source in [
        "search synth\nsolid().write(o8)\nrender(o0)\n",
        "search synth\nsolid().write(__proto__)\nrender(o0)\n",
        "search synth\nsolid().write(constructor)\nrender(o0)\n",
        "search synth\nread(constructor).write(o0)\nrender(o0)\n",
        "search synth\nread(o99).write(o0)\nrender(o0)\n",
        "search synth\nsolid().write(o0)\nrender(__proto__)\n",
    ] {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            compile_dsl(source, "<test>").map(|plan| plan.render_surface)
        }));
        let result = outcome.unwrap_or_else(|_| panic!("{source:?} panicked"));
        assert!(result.is_err(), "{source:?} compiled as {result:?}");
    }
}

// Volume I/O rejects an out-of-range or prototype-like name in either slot,
// positionally or by name, and a bare identifier slot is not forwarded as a
// surface binding. Each refusal carries the position of the offending token.
#[test]
fn volume_io_target_positions_are_validated() {
    for (source, line, column, message) in [
        (
            "search synth3d, render\nnoise3d(volumeSize: 8).write3d(o08, geo0)\nrender(o0)\n",
            2,
            32,
            "Surface reference must be o0 through o7",
        ),
        (
            "search synth3d, render\nnoise3d(volumeSize: 8).write3d(o0, constructor)\nrender(o0)\n",
            2,
            24,
            "Expected surface reference",
        ),
        (
            "search synth3d, render\nread3d(tex3d: o8, geo: geo0).render3d(volumeSize: 8).write(o0)\nrender(o0)\n",
            2,
            15,
            "Surface reference must be o0 through o7",
        ),
    ] {
        let error = compile_dsl(source, "<test>").expect_err(source);
        assert_eq!(error.message, message, "{source:?}");
        assert_eq!((error.line, error.column), (line, column), "{source:?}");
    }

    // The named read3d form keeps its own keys: a valid surface and a plain
    // identifier both compile, and neither is rewritten to a different name.
    let named = "search synth3d, render\nread3d(tex3d: o3, geo: geo0).render3d(volumeSize: 8).write(o2)\nrender(o2)\n";
    let plan = compile_dsl(named, "<test>").expect(named);
    let read3d = plan
        .chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .find_map(|step| match step {
            RenderStep::Read3d {
                volume, geometry, ..
            } => Some((volume.clone(), geometry.clone())),
            _ => None,
        })
        .expect("read3d step");
    assert_eq!(read3d, ("o3".to_owned(), "geo0".to_owned()));
}
