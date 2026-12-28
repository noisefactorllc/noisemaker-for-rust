//! Shader-source preflight for GLSL/WGSL stages.
//!
//! Shader sources read CR (`\r`), CRLF (`\r\n`) and LF (`\n`) as line breaks, so
//! a `//` comment that ends at a bare CR must not swallow the declaration on the
//! next line. This module normalizes line breaks first, strips comments, and
//! reports the pieces the 2.x pipeline preflights: the `#version` header,
//! uniform bindings and `main` entry points. The DSL lexer is untouched; it
//! stays LF-only.

/// The preflight facts a shader stage contributes to the 2.x pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShaderPreflight {
    /// The `#version` directive line, if the stage declares one.
    pub version_header: Option<String>,
    /// `type name` for every uniform declaration, in source order.
    pub uniform_bindings: Vec<String>,
    /// Entry-point names declared with `void` (GLSL) or `fn` (WGSL).
    pub entry_points: Vec<String>,
}

/// Rewrite CRLF and lone CR as LF so every shader line break is a `\n`.
pub fn normalize_line_breaks(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(character);
        }
    }
    out
}

/// Remove `//` line comments and `/* ... */` block comments.
///
/// Line breaks survive, so the stripped source keeps the same lines as the
/// normalized input. GLSL and WGSL have no string literals, so a `//` run is
/// unambiguous: it ends at the next line break, CR or LF.
pub fn strip_comments(source: &str) -> String {
    let normalized = normalize_line_breaks(source);
    let bytes = normalized.as_bytes();
    let mut out = String::with_capacity(normalized.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let next = bytes.get(index + 1).copied();
        if byte == b'/' && next == Some(b'/') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if byte == b'/' && next == Some(b'*') {
            index += 2;
            while index < bytes.len() {
                if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    index += 2;
                    break;
                }
                if bytes[index] == b'\n' {
                    out.push('\n');
                }
                index += 1;
            }
            out.push(' ');
            continue;
        }
        let character = normalized[index..].chars().next().unwrap_or_default();
        out.push(character);
        index += character.len_utf8();
    }
    out
}

/// Collect the `#version` header, uniform bindings and entry points.
pub fn preflight(source: &str) -> ShaderPreflight {
    let mut result = ShaderPreflight::default();
    for line in strip_comments(source).lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("#version") && result.version_header.is_none() {
            result.version_header = Some(trimmed.to_string());
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("uniform ") {
            let declaration = rest.trim_end().trim_end_matches(';');
            let mut words = declaration.split_whitespace();
            if let (Some(kind), Some(name)) = (words.next(), words.next()) {
                result.uniform_bindings.push(format!("{kind} {name}"));
            }
            continue;
        }
        if let Some(name) = entry_point_name(trimmed) {
            result.entry_points.push(name);
        }
    }
    result
}

fn entry_point_name(line: &str) -> Option<String> {
    let (prefix, after) = line.split_once("main(")?;
    let declares_fn = prefix.trim_end().ends_with("void") || prefix.trim_end().ends_with("fn");
    if !declares_fn {
        return None;
    }
    let ends_declaration = after.starts_with(')') || after.trim_start().starts_with('(');
    ends_declaration.then(|| "main".to_string())
}
