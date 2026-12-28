//! Regression tests: CR-only and CRLF shader sources must preflight exactly
//! like LF sources.
//!
//! GLSL/WGSL read a bare CR as a line break, so a `//` comment ending at CR must
//! not swallow the next declaration. The DSL lexer is out of scope: it stays
//! LF-only (see test_diagnostic_locations.js lines 10-11). Every expectation
//! here is derived from the LF input, so a CR/CRLF source can only pass by
//! matching LF behaviour byte for byte after line-break normalization.

use crate::shader_preflight::{ShaderPreflight, normalize_line_breaks, preflight, strip_comments};

const STAGE: &str = "#version 300 es\n\
uniform float hardness; // amount\n\
uniform vec2 offset;\n\
in vec2 vUv;\n\
out vec4 fragColor;\n\
void main() { fragColor = vec4(vUv, hardness, 1.0); } // tail\n";

const BLOCKY: &str = "// one\n\
uniform float a;\n\
/* two\n lines */\n\
uniform float b; // three\n";

fn retarget(text: &str, eol: &str) -> String {
    text.replace('\n', eol)
}

fn as_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn key(result: &ShaderPreflight) -> ShaderPreflight {
    ShaderPreflight {
        version_header: result.version_header.as_deref().map(as_lf),
        uniform_bindings: result.uniform_bindings.iter().map(|s| as_lf(s)).collect(),
        entry_points: result.entry_points.clone(),
    }
}

fn variants() -> [(&'static str, &'static str); 2] {
    [("cr", "\r"), ("crlf", "\r\n")]
}

#[test]
fn shader_cr_comment_stripping_preflight_matches_lf() {
    let base = preflight(STAGE);
    assert_eq!(base.version_header.as_deref(), Some("#version 300 es"));
    assert_eq!(base.uniform_bindings, ["float hardness", "vec2 offset"]);
    assert_eq!(base.entry_points, ["main"]);
    for (name, eol) in variants() {
        assert_eq!(key(&preflight(&retarget(STAGE, eol))), key(&base), "{name}");
    }
}

#[test]
fn shader_cr_comment_stripping_line_comment_ends_at_cr() {
    let base = strip_comments("uniform float a; // note\nuniform float b;\n");
    assert_eq!(base, "uniform float a; \nuniform float b;\n");
    for (name, eol) in variants() {
        let source = retarget("uniform float a; // note\nuniform float b;\n", eol);
        assert_eq!(as_lf(&strip_comments(&source)), as_lf(&base), "{name}");
    }
    // Raw, un-normalized CR source: the `//` run stops at the CR.
    let raw = strip_comments("uniform float a; // note\runiform float b;");
    assert!(!raw.contains("note"), "{raw:?}");
    assert!(raw.contains("uniform float b;"), "{raw:?}");
}

#[test]
fn shader_cr_comment_stripping_strips_block_and_line_comments() {
    let base = strip_comments(BLOCKY);
    assert!(!base.contains("one"), "{base:?}");
    assert!(!base.contains("three"), "{base:?}");
    assert!(!base.contains("two"), "{base:?}");
    assert!(base.contains("uniform float a;"), "{base:?}");
    assert!(base.contains("uniform float b;"), "{base:?}");
    for (name, eol) in variants() {
        let stripped = strip_comments(&retarget(BLOCKY, eol));
        assert_eq!(stripped.lines().count(), base.lines().count(), "{name}");
        assert_eq!(as_lf(&stripped), as_lf(&base), "{name}");
    }
    // A `//` run must end at a bare CR, not at end of input.
    let raw = strip_comments("// one\runiform float b; // three\r");
    assert!(!raw.contains("one"), "{raw:?}");
    assert!(!raw.contains("three"), "{raw:?}");
    assert!(raw.contains("uniform float b;"), "{raw:?}");
}

#[test]
fn shader_cr_comment_stripping_normalizes_every_line_break() {
    for (name, eol) in variants() {
        let normalized = normalize_line_breaks(&retarget(STAGE, eol));
        assert_eq!(normalized, normalize_line_breaks(STAGE), "{name}");
        assert!(!normalized.contains('\r'), "{name}");
    }
    assert_eq!(normalize_line_breaks("a\r\nb\rc\nd"), "a\nb\nc\nd");
}
