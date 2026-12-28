//! Serializes a parsed DSL program back to DSL source.
//!
//! Upstream's `lang/unparser.js` prints an argument value by its `kind`, so an
//! action value (`() => time`) serialized as a plain object became the literal
//! text `[object Object]` and the DSL no longer parsed. This port prints every
//! value it can hold, including an action value, with colon-separated named
//! arguments so the result parses back to the same program.
use std::fmt::Write as _;

use super::{
    DslBinding, DslCall, DslChain, DslChainElement, DslControl, DslPart, DslProgram, DslSubchain,
    DslValue, PartItem, ScalarExpression, ShadersPragma,
};

/// Writes `program` as DSL source that `parse_dsl` reads back as the same
/// program (locations differ, since they name the new source).
#[must_use]
pub fn unparse_dsl(program: &DslProgram) -> String {
    let mut out = String::new();
    // `parse_dsl` accepts `shaders(...)` only after `search`, so the search
    // line comes first here too.
    if !program.search.is_empty() {
        out.push_str("search ");
        out.push_str(&program.search.join(", "));
        out.push('\n');
    }
    if let Some(shaders) = &program.shaders {
        write_shaders(&mut out, shaders);
    }
    if let Some(seed) = program.seed {
        let _ = writeln!(out, "seed {seed}");
    }
    if let Some(gamut) = program.gamut {
        let _ = writeln!(out, "gamut {gamut}");
    }
    if let Some(migration) = program.migration {
        let _ = writeln!(out, "migration {migration}");
    }
    for part in &program.parts {
        write_part(&mut out, part);
    }
    for binding in &program.bindings {
        write_binding(&mut out, binding, "");
    }
    for chain in &program.chains {
        write_chain(&mut out, chain, "");
        out.push('\n');
    }
    if let Some(render) = &program.render {
        let _ = writeln!(out, "render({})", render.name);
    }
    out
}

fn write_shaders(out: &mut String, shaders: &ShadersPragma) {
    // `parse_shaders_pragma` reads a numeric version (`shaders 1`, `shaders
    // 1.0.353`) and derives the precision from how many parts it has, so the
    // version alone round-trips; the precision field is not source text.
    let _ = writeln!(out, "shaders {}", shaders.version);
}

fn write_part(out: &mut String, part: &DslPart) {
    let _ = writeln!(out, "part {} {{", part.name);
    write_body(out, &part.body);
    out.push_str("}\n");
}

fn write_body(out: &mut String, body: &[PartItem]) {
    for item in body {
        match item {
            PartItem::Let(binding) => write_binding(out, binding, "  "),
            PartItem::Chain(chain) => {
                out.push_str("  ");
                write_chain(out, chain, "  ");
                out.push('\n');
            }
            PartItem::Tail(chain) => {
                out.push_str("  .");
                write_chain(out, chain, "  ");
                out.push('\n');
            }
        }
    }
}

fn write_binding(out: &mut String, binding: &DslBinding, indent: &str) {
    let _ = write!(out, "{indent}let {} = ", binding.name);
    write_value(out, &binding.value, indent);
    out.push('\n');
}

// A chain written after `part {` or on a `let` value starts without its leading
// dot, so the caller prints the dot it needs.
fn write_chain(out: &mut String, chain: &DslChain, indent: &str) {
    let mut first = true;
    for element in &chain.calls {
        if !first {
            out.push('.');
        }
        first = false;
        write_element(out, element, indent);
    }
}

fn write_element(out: &mut String, element: &DslChainElement, indent: &str) {
    match element {
        DslChainElement::Call(call) => write_call(out, call, indent),
        DslChainElement::Subchain(subchain) => write_subchain(out, subchain, indent),
        DslChainElement::Maybe {
            probability, body, ..
        } => {
            out.push_str("maybe(");
            write_value(out, probability, indent);
            out.push_str(") {\n");
            write_body(out, body);
            let _ = write!(out, "{indent}}}");
        }
        DslChainElement::Control(control) => write_control(out, control, indent),
    }
}

fn write_control(out: &mut String, control: &DslControl, indent: &str) {
    match control {
        DslControl::If(branches) => {
            for (index, branch) in branches.iter().enumerate() {
                let keyword = match (index, &branch.condition) {
                    (0, _) => "if",
                    (_, Some(_)) => "elif",
                    (_, None) => "else",
                };
                if index > 0 {
                    out.push(' ');
                }
                out.push_str(keyword);
                if let Some(condition) = &branch.condition {
                    out.push('(');
                    write_value(out, condition, indent);
                    out.push(')');
                }
                out.push_str(" {\n");
                write_body(out, &branch.body);
                let _ = write!(out, "{indent}}}");
            }
        }
        DslControl::Break => out.push_str("break"),
        DslControl::Continue => out.push_str("continue"),
        DslControl::Return(value) => {
            out.push_str("return");
            if let Some(value) = value {
                out.push(' ');
                write_value(out, value, indent);
            }
        }
    }
}

fn write_subchain(out: &mut String, subchain: &DslSubchain, indent: &str) {
    // The arguments are read back by `parse_subchain`, which accepts a leading
    // string as `name` or `name:`/`id:` string pairs and rejects a bare word.
    out.push_str("subchain(");
    let mut argument = false;
    if let Some(name) = &subchain.name {
        out.push_str("name: ");
        write_string(out, name);
        argument = true;
    }
    if let Some(id) = &subchain.id {
        if argument {
            out.push_str(", ");
        }
        out.push_str("id: ");
        write_string(out, id);
    }
    out.push_str(") {\n");
    // Every element of the body is dot-prefixed, including the first one.
    for call in &subchain.body {
        out.push_str("  .");
        write_call(out, call, indent);
        out.push('\n');
    }
    let _ = write!(out, "{indent}}}");
}

fn write_call(out: &mut String, call: &DslCall, indent: &str) {
    if let Some(namespace) = &call.namespace {
        let _ = write!(out, "from({namespace}, ");
        write_call(out, &plain(call), indent);
        out.push(')');
        return;
    }
    out.push_str(&call.name);
    out.push('(');
    for (index, argument) in call.args.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        if let Some(name) = &argument.name {
            let _ = write!(out, "{name}: ");
        }
        write_value(out, &argument.value, indent);
    }
    out.push(')');
}

// `from(...)` would read the namespace back off the inner call, so the inner
// call is printed without it.
fn plain(call: &DslCall) -> DslCall {
    let mut plain = call.clone();
    plain.namespace = None;
    plain
}

fn write_value(out: &mut String, value: &DslValue, indent: &str) {
    match value {
        DslValue::Function(expression) => {
            out.push_str("() => ");
            write_scalar(out, expression);
        }
        DslValue::Number(number) => out.push_str(&number_text(*number)),
        DslValue::String(text) => write_string(out, text),
        DslValue::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        DslValue::Array { values, .. } => {
            out.push('[');
            for (index, item) in values.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_value(out, item, indent);
            }
            out.push(']');
        }
        DslValue::Surface(surface) => out.push_str(&surface.name),
        DslValue::Vector { width, values, .. } => {
            let _ = write!(out, "vec{width}(");
            for (index, item) in values.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_value(out, item, indent);
            }
            out.push(')');
        }
        DslValue::Identifier { name, .. } => out.push_str(name),
        // `parse_value_expression` is precedence-driven and keeps no
        // grouping node, so an operand is parenthesized the way
        // `write_scalar` does it; otherwise `(1 - 2) * 3` would read back
        // as `1 - (2 * 3)`.
        DslValue::Unary {
            operator, argument, ..
        } => {
            out.push_str(operator);
            write_value(out, argument, indent);
        }
        DslValue::Binary {
            operator,
            left,
            right,
            ..
        } => {
            out.push('(');
            write_value(out, left, indent);
            let _ = write!(out, " {operator} ");
            write_value(out, right, indent);
            out.push(')');
        }
        DslValue::Call(call) => write_call(out, call, indent),
        DslValue::Chain(chain) => write_chain(out, chain, indent),
    }
}

fn write_string(out: &mut String, text: &str) {
    // A raw line break would end the literal, so the control characters that
    // the lexer decodes are written back as escapes; the reprint then reads
    // back as the same value instead of failing on its second pass.
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    let _ = write!(out, "\"{escaped}\"");
}

// `parse_dsl` reads a scalar back from this text, so a whole number keeps
// its point (`2` would read as an integer expression only by luck of f64
// parsing) and the two non-finite values keep the expression that made them.
fn number_text(number: f64) -> String {
    if number.is_nan() {
        return "(0 / 0)".into();
    }
    if number.is_infinite() {
        return if number > 0.0 {
            "(1 / 0)".into()
        } else {
            "(-1 / 0)".into()
        };
    }
    let text = format!("{number}");
    if text.contains(['.', 'e', 'E']) {
        text
    } else {
        format!("{text}.0")
    }
}

fn write_scalar(out: &mut String, expression: &ScalarExpression) {
    match expression {
        ScalarExpression::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        ScalarExpression::Number(number) => out.push_str(&number_text(*number)),
        ScalarExpression::State(name) => out.push_str(name),
        ScalarExpression::Unary(operator, argument) => {
            out.push_str(operator);
            write_scalar(out, argument);
        }
        ScalarExpression::Binary(operator, left, right) => {
            out.push('(');
            write_scalar(out, left);
            let _ = write!(out, " {operator} ");
            write_scalar(out, right);
            out.push(')');
        }
        ScalarExpression::Math(name, args) => {
            let _ = write!(out, "Math.{name}(");
            for (index, arg) in args.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_scalar(out, arg);
            }
            out.push(')');
        }
    }
}
