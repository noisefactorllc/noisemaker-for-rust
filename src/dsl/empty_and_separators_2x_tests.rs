//! Empty, whitespace-only and comment-only programs, plus `;` statement
//! separators, in the 2.x DSL.
//!
//! The canonical 2.x lexer emits no token for whitespace or for `//` and
//! `/* */` comments, so a program with no code is the EOF sentinel alone and the
//! parser accepts it as a program with zero statements; the compiler then
//! reports the missing `search` directive rather than panicking. `;` is a
//! `Punctuation` token that the parser skips between statements, so leading,
//! trailing and repeated semicolons are accepted while a statement that follows
//! `render` is still rejected. A `;` inside a string literal is content, never a
//! separator. Every span below is the one the tokenizer reports for the real
//! source, so blank lines, comment lines and semicolons each move the following
//! token by their own width.
use super::{
    DslChain, DslChainElement, DslError, DslProgram, DslValue, Token, TokenKind, compile_dsl,
    parse_dsl, tokenize_dsl,
};

const SOURCE_NAME: &str = "empty.dsl";

fn tokens(source: &str) -> Vec<Token> {
    tokenize_dsl(source, SOURCE_NAME).expect("source tokenizes")
}

/// The EOF sentinel, which is the only token a program text never precedes.
fn eof(source: &str) -> Token {
    let all = tokens(source);
    let last = all.last().expect("the tokenizer always pushes EOF").clone();
    assert_eq!(last.kind, TokenKind::Eof, "{all:?}");
    last
}

/// Every token except EOF, as (lexeme, line, column), so a spurious token shows.
fn parts(source: &str) -> Vec<(String, usize, usize)> {
    tokens(source)
        .into_iter()
        .filter(|token| token.kind != TokenKind::Eof)
        .map(|token| (token.lexeme, token.line, token.column))
        .collect()
}

fn program(source: &str) -> DslProgram {
    parse_dsl(source, SOURCE_NAME).expect("source parses")
}

fn is_empty(program: &DslProgram) -> bool {
    program.search.is_empty()
        && program.shaders.is_none()
        && program.seed.is_none()
        && program.gamut.is_none()
        && program.migration.is_none()
        && program.parts.is_empty()
        && program.bindings.is_empty()
        && program.chains.is_empty()
        && program.render.is_none()
}

/// Every call name of every top-level chain, in source order.
fn call_names(program: &DslProgram) -> Vec<String> {
    program
        .chains
        .iter()
        .flat_map(|chain: &DslChain| chain.calls.iter())
        .filter_map(|element| match element {
            DslChainElement::Call(call) => Some(call.name.clone()),
            _ => None,
        })
        .collect()
}

/// Sources holding no statements, the line/column the EOF sentinel reports, and
/// whether the parsed program's own `loc` is that same position. A program that
/// begins with `;` is located at its first non-trivia token, so its `loc` is the
/// separator's position while EOF sits past it.
const EMPTY_SOURCES: [(&str, usize, usize, bool); 7] = [
    ("", 1, 1, true),
    ("   \t\n\r\n  ", 3, 3, true),
    ("// only a comment\n", 2, 1, true),
    ("/* block only */\n\t\n", 3, 1, true),
    ("//a\n/*b*/\n//c\n", 4, 1, true),
    ("\r\n\t\r\n", 3, 1, true),
    ("; // only\n", 2, 1, false),
];

#[test]
fn empty_programs_2x_tokenize_to_one_eof_at_the_end_of_the_source() {
    for (source, line, column, _) in EMPTY_SOURCES {
        let all = tokens(source);
        let sentinel = all.last().expect("the tokenizer always pushes EOF");
        assert_eq!(sentinel.kind, TokenKind::Eof, "{source:?}: {all:?}");
        assert_eq!(sentinel.lexeme, "", "{source:?}");
        assert_eq!(
            (sentinel.line, sentinel.column),
            (line, column),
            "{source:?}"
        );
        // The sentinel points past the last byte: no byte is left unscanned.
        assert_eq!(sentinel.index, source.len(), "{source:?}");
        // Whitespace and comments produce no token of their own; a lone `;`
        // is the only source here that is not pure trivia.
        let code: Vec<&Token> = all
            .iter()
            .filter(|token| token.kind != TokenKind::Eof && token.lexeme != ";")
            .collect();
        assert!(code.is_empty(), "{source:?}: {code:?}");
    }
    assert_eq!(tokens("").len(), 1);
    assert_eq!(tokens("   \t\n\r\n  ").len(), 1);
    assert_eq!(tokens("// only a comment\n").len(), 1);
    assert_eq!(tokens("; // only\n").len(), 2, "the `;` and EOF");
}

#[test]
fn empty_programs_2x_parse_to_a_program_with_no_statements() {
    for (source, line, column, loc_is_eof) in EMPTY_SOURCES {
        assert_eq!(parts(source).len(), usize::from(source.contains(';')));
        let parsed = program(source);
        assert!(is_empty(&parsed), "{source:?} => {parsed:?}");
        // Without separators the program starts at EOF; with a leading `;` it
        // starts at that separator, which is the first non-trivia token.
        let expected = if loc_is_eof { (line, column) } else { (1, 1) };
        assert_eq!((parsed.loc.line, parsed.loc.column), expected, "{source:?}");
    }
}

#[test]
fn empty_programs_2x_compile_reports_the_missing_search_directive() {
    // Not a panic and not a second token: the first statement is genuinely
    // absent, which is exactly what the compiler's search check reports.
    for (source, line, column, loc_is_eof) in EMPTY_SOURCES {
        let error: DslError = compile_dsl(source, SOURCE_NAME).expect_err(source);
        assert_eq!(
            error.message, "Missing required search directive",
            "{source:?}"
        );
        // The compiler blames the program's own start, which is EOF when there
        // is no code and the first `;` when the text begins with one.
        let parsed = program(source);
        assert_eq!(
            (error.line, error.column),
            (parsed.loc.line, parsed.loc.column),
            "{source:?}"
        );
        let sentinel = eof(source);
        if loc_is_eof {
            assert_eq!((error.line, error.column), (sentinel.line, sentinel.column));
        }
        assert_eq!(
            (sentinel.line, sentinel.column),
            (line, column),
            "{source:?}"
        );
    }
}

#[test]
fn semicolons_2x_separate_top_level_statements_like_newlines() {
    // The same three statements, written with newlines and with semicolons,
    // must produce the same chains, directives and render.
    let newlines = "search synth\nnoise().write(o0)\nnoise().write(o1)\nrender(o0)\n";
    let semicolons = "search synth;noise().write(o0);noise().write(o1);render(o0)";
    let mixed = "search synth\n;noise().write(o0);;\nnoise().write(o1);;;render(o0);;";
    for source in [newlines, semicolons, mixed] {
        let parsed = program(source);
        assert_eq!(parsed.search, vec!["synth".to_string()], "{source:?}");
        assert_eq!(
            call_names(&parsed),
            ["noise", "write", "noise", "write"],
            "{source:?}"
        );
        assert_eq!(
            parsed.render.map(|render| render.name),
            Some("o0".to_string()),
            "{source:?}"
        );
        assert!(
            parsed.bindings.is_empty() && parsed.parts.is_empty(),
            "{source:?}"
        );
        assert_eq!(parsed.chains.len(), 2, "{source:?}");
    }
    // Apart from the separators themselves, the token text agrees. Positions are
    // compared separately: a separator occupies a column the newline form
    // spends on nothing, so one-line statements must sit elsewhere.
    let without_separators = |source: &str| -> Vec<String> {
        parts(source)
            .into_iter()
            .map(|(lexeme, _, _)| lexeme)
            .filter(|lexeme| lexeme != ";")
            .collect()
    };
    assert_eq!(without_separators(newlines), without_separators(semicolons));
    // A semicolon is a `Punctuation` token, not part of either neighbour.
    let wrote = parts("search synth;noise().write(o0)\nrender(o0)\n");
    assert_eq!(wrote[2], (";".to_string(), 1, 13));
    assert_eq!(wrote[3], ("noise".to_string(), 1, 14));
}

#[test]
fn semicolons_2x_leading_and_consecutive_semicolons_are_skipped() {
    let source = ";;;\nsearch synth;;\nseed 3;;\nnoise().write(o0);;\nrender(o0);;;";
    let parsed = program(source);
    assert_eq!(parsed.search, vec!["synth".to_string()]);
    assert_eq!(parsed.seed, Some(3));
    assert_eq!(call_names(&parsed), ["noise", "write"]);
    assert_eq!(
        parsed.render.map(|render| render.name),
        Some("o0".to_string())
    );
    assert_eq!(parsed.chains.len(), 1);
    // Two separators after `seed 3` end no statement early: the number is 3.
    let direct = program("search synth;;seed 3;;\nnoise().write(o0)\nrender(o0)\n");
    assert_eq!(direct.seed, Some(3));
    assert_eq!(direct.chains.len(), 1);
    assert!(
        compile_dsl(
            "search synth;;seed 3;;\nnoise().write(o0)\nrender(o0)\n",
            SOURCE_NAME
        )
        .is_ok()
    );
    // A bare semicolon program is still a program with no statements, and its
    // location is its first separator: `;` at 1:1, while leading blanks push it
    // to 1:3.
    for (separators, line, column) in [
        (";", 1, 1),
        (";;;", 1, 1),
        ("; ;\n\t;;", 1, 1),
        ("  ;\n\t;;\n", 1, 3),
    ] {
        let empty = program(separators);
        assert!(is_empty(&empty), "{separators:?}");
        assert_eq!(
            (empty.loc.line, empty.loc.column),
            (line, column),
            "{separators:?}"
        );
    }
}

#[test]
fn semicolons_2x_inside_a_block_are_skipped_without_adding_statements() {
    let source = "search synth\npart p {\n;\nnoise().write(o0);;\n;\n}\nrender(o0)\n";
    let parsed = program(source);
    assert_eq!(parsed.parts.len(), 1);
    assert_eq!(parsed.parts[0].name, "p");
    assert_eq!(parsed.parts[0].body.len(), 1, "{:?}", parsed.parts[0].body);
    assert_eq!(
        parsed.chains.len(),
        0,
        "a part body is not a top-level chain"
    );
    assert_eq!(
        parsed.render.map(|render| render.name),
        Some("o0".to_string())
    );
    // A `;` also separates calls inside one chain, so a chain written with
    // separators still ends with its single `write`.
    let chained = program("search synth\nnoise()\nrender(o0)\n");
    assert_eq!(chained.chains[0].calls.len(), 1);
    let separated = program("search synth\nnoise();;\nrender(o0)\n");
    assert_eq!(separated.chains[0].calls.len(), 1);
}

#[test]
fn semicolons_2x_only_trailing_ones_may_follow_render() {
    // `render` is the last statement: trailing separators are accepted, and a
    // statement after them is rejected at its own position.
    let parsed = program("search synth\nnoise().write(o0)\nrender(o0);\n;\n;;\n");
    assert_eq!(
        parsed.render.map(|render| render.name),
        Some("o0".to_string())
    );
    let error: DslError = parse_dsl(
        "search synth\nnoise().write(o0)\nrender(o0);\nnoise()\n",
        SOURCE_NAME,
    )
    .expect_err("a statement after render");
    assert_eq!(error.message, "Expected end of input");
    assert_eq!((error.line, error.column), (4, 1), "{error}");
    // Same on one line: the column is the statement's own start, not the `;`.
    let inline = parse_dsl(
        "search synth\nnoise().write(o0)\nrender(o0);noise()\n",
        SOURCE_NAME,
    )
    .expect_err("a statement after render on the same line");
    assert_eq!(inline.message, "Expected end of input");
    assert_eq!((inline.line, inline.column), (3, 12), "{inline}");
    // A comment after the last separator is still trivia, so it is accepted.
    assert!(parse_dsl("search synth\nnoise()\nrender(o0); // done\n", SOURCE_NAME).is_ok());
    assert!(
        parse_dsl(
            "search synth\nnoise()\nrender(o0)\n// trailing comment\n",
            SOURCE_NAME
        )
        .is_ok()
    );
}

#[test]
fn semicolons_2x_inside_string_literals_stay_string_characters() {
    // The literals' `;` are content, so the stream holds exactly the two
    // separators written after the calls and each value keeps its characters.
    let source = "search synth\nnoise(text: \"a;b\");noise(text: \";;\");write(o0)\nrender(o0)\n";
    let separators: Vec<(String, usize, usize)> = parts(source)
        .into_iter()
        .filter(|(lexeme, _, _)| lexeme == ";")
        .collect();
    assert_eq!(
        separators,
        vec![(";".to_string(), 2, 19), (";".to_string(), 2, 37)]
    );
    let strings: Vec<(String, Option<String>)> = tokens(source)
        .into_iter()
        .filter(|token| token.kind == TokenKind::String)
        .map(|token| (token.lexeme, token.string_value))
        .collect();
    assert_eq!(
        strings,
        vec![
            ("\"a;b\"".to_string(), Some("a;b".to_string())),
            ("\";;\"".to_string(), Some(";;".to_string())),
        ]
    );
    let parsed = program(source);
    assert_eq!(call_names(&parsed), ["noise", "noise", "write"]);
    let DslChainElement::Call(call) = &parsed.chains[1].calls[0] else {
        panic!("the second chain is a call");
    };
    assert_eq!(call.args[0].value, DslValue::String(";;".to_string()));
    // The statement after the literal is separate, not glued to it.
    assert_eq!(parsed.chains.len(), 3);
    let DslChainElement::Call(write) = &parsed.chains[2].calls[0] else {
        panic!("the write after the separator is its own statement");
    };
    assert_eq!(write.name, "write");
    // The same holds with CRLF endings: a separator outside the literal is
    // still found, and the EOF index equals the whole source length.
    let crlf = source.replace('\n', "\r\n");
    assert_eq!(
        parts(&crlf)
            .into_iter()
            .filter(|(lexeme, _, _)| lexeme == ";")
            .count(),
        2
    );
    let sentinel = eof(&crlf);
    assert_eq!(sentinel.index, crlf.len());
    assert_eq!((sentinel.line, sentinel.column), (4, 1));
}

#[test]
fn semicolons_2x_spans_after_blank_comment_and_separator_lines_stay_accurate() {
    // Lines 1-2 blank, line 3 a line comment, line 4 blank, then the program.
    // Line 5 `search synth`, line 6 a bare `;`, line 7 two leading `;` then the
    // call, line 8 the call, line 9 `render(o0)` and three separators.
    let source =
        "\n\n// comment\n\nsearch synth\n;\n;;noise().write(o0);\nnoise().write(o1)\nrender(o0);;;";
    let expected = vec![
        ("search".to_string(), 5, 1),
        ("synth".to_string(), 5, 8),
        (";".to_string(), 6, 1),
        (";".to_string(), 7, 1),
        (";".to_string(), 7, 2),
        ("noise".to_string(), 7, 3),
        ("(".to_string(), 7, 8),
        (")".to_string(), 7, 9),
        (".".to_string(), 7, 10),
        ("write".to_string(), 7, 11),
        ("(".to_string(), 7, 16),
        ("o0".to_string(), 7, 17),
        (")".to_string(), 7, 19),
        (";".to_string(), 7, 20),
        ("noise".to_string(), 8, 1),
        ("(".to_string(), 8, 6),
        (")".to_string(), 8, 7),
        (".".to_string(), 8, 8),
        ("write".to_string(), 8, 9),
        ("(".to_string(), 8, 14),
        ("o1".to_string(), 8, 15),
        (")".to_string(), 8, 17),
        ("render".to_string(), 9, 1),
        ("(".to_string(), 9, 7),
        ("o0".to_string(), 9, 8),
        (")".to_string(), 9, 10),
        (";".to_string(), 9, 11),
        (";".to_string(), 9, 12),
        (";".to_string(), 9, 13),
    ];
    assert_eq!(parts(source), expected);
    // The sentinel sits right after the last separator on line 9.
    let sentinel = eof(source);
    assert_eq!((sentinel.line, sentinel.column), (9, 14));
    assert_eq!(sentinel.index, source.len());
    // The program itself still starts after the blank and comment lines.
    let parsed = program(source);
    assert_eq!((parsed.loc.line, parsed.loc.column), (5, 1));
    assert_eq!(parsed.chains.len(), 2);
    assert_eq!(
        parsed.render.map(|render| render.name),
        Some("o0".to_string())
    );
    // A leading block comment is one line more than its own width suggests,
    // because it moves the following token past the newline after it.
    let inline = "\n/* ; */ search synth;\nnoise().write(o0)\nrender(o0)\n";
    assert_eq!(parts(inline)[0], ("search".to_string(), 2, 9));
    assert_eq!(parts(inline)[1], ("synth".to_string(), 2, 16));
}
