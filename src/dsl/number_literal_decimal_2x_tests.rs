// Leading-zero decimal fractions and the decimal member separator in the
// canonical noisemaker 2.x DFS lexer. A digit run (however many leading zeros)
// forms the integer part, a dot only continues the literal when a digit follows
// it, and any other dot is the separator punctuation that starts a member.
use super::{Token, TokenKind, tokenize_dsl};

// Kind, lexeme, numeric value, line, column for every token, so a split is
// asserted exactly and no stray token is ignored.
fn scanned(source: &str) -> Vec<(TokenKind, String, Option<f64>, usize, usize)> {
    tokenize_dsl(source, "<test>")
        .expect("source tokenizes")
        .into_iter()
        .map(|token| {
            (
                token.kind,
                token.lexeme,
                token.number_value,
                token.line,
                token.column,
            )
        })
        .collect()
}

// Numbers only, as (kind, lexeme, value, line, column).
fn numbers(source: &str) -> Vec<(TokenKind, String, Option<f64>, usize, usize)> {
    scanned(source)
        .into_iter()
        .filter(|token| token.0 == TokenKind::Number)
        .collect()
}

// Kind and lexeme for every token; used for the depth-0 separator splits.
fn lexemes(source: &str) -> Vec<(TokenKind, String)> {
    tokenize_dsl(source, "<test>")
        .expect("source tokenizes")
        .into_iter()
        .map(|token| (token.kind, token.lexeme))
        .collect()
}

#[test]
fn number_literal_decimal_2x_leading_zero_fraction_is_decimal() {
    // The value is the decimal the spelling denotes: no octal reading, no
    // range error, and the spelling is kept byte for byte.
    assert_eq!(
        scanned("00.5"),
        vec![
            (TokenKind::Number, "00.5".to_string(), Some(0.5), 1, 1),
            (TokenKind::Eof, String::new(), None, 1, 5),
        ]
    );
    assert_eq!(
        scanned("000.25"),
        vec![
            (TokenKind::Number, "000.25".to_string(), Some(0.25), 1, 1),
            (TokenKind::Eof, String::new(), None, 1, 7),
        ]
    );
    // Both lexemes carry different values, so a shared constant cannot satisfy
    // the pair.
    assert_ne!(numbers("00.5")[0].2, numbers("000.25")[0].2);
}

#[test]
fn number_literal_decimal_2x_leading_zero_fraction_as_argument() {
    // The literal keeps its value in argument position and the member after it
    // still binds to the call.
    for (source, lexeme, value) in [
        ("noise(seed: 00.5)", "00.5", 0.5),
        ("noise(seed: 000.25)", "000.25", 0.25),
    ] {
        let found: Vec<Token> = tokenize_dsl(source, "<test>")
            .expect("call tokenizes")
            .into_iter()
            .filter(|token| token.kind == TokenKind::Number)
            .collect();
        assert_eq!(found.len(), 1, "{source}: one number");
        assert_eq!(found[0].lexeme, lexeme, "{source}");
        assert_eq!(found[0].number_value, Some(value), "{source}");
        assert_eq!((found[0].line, found[0].column), (1, 13), "{source}");
    }
    // On a later line the literal reports that line, its own column and the
    // byte offset where it starts.
    let placed = tokenize_dsl("search synth\nnoise(seed: 000.25)", "<test>").expect("still lexes");
    let placed_number = placed
        .iter()
        .find(|token| token.kind == TokenKind::Number)
        .expect("a number on the second line");
    assert_eq!((placed_number.line, placed_number.column), (2, 13));
    assert_eq!(placed_number.index, 25);
}

#[test]
fn number_literal_decimal_2x_leading_zero_controls() {
    // Control: dropping the leading zeros keeps the decimal value.
    for (padded, unpadded, value) in [
        ("00.5", "0.5", 0.5),
        ("000.25", "0.25", 0.25),
        ("00.5", ".5", 0.5),
    ] {
        assert_eq!(numbers(padded)[0].2, Some(value), "{padded}");
        assert_eq!(numbers(unpadded)[0].2, Some(value), "{unpadded}");
    }
    // Control: a leading-zero integer stays an integer.
    assert_eq!(
        scanned("0005"),
        vec![
            (TokenKind::Number, "0005".to_string(), Some(5.0), 1, 1),
            (TokenKind::Eof, String::new(), None, 1, 5),
        ]
    );
    // Control: no fraction is joined across a separator.
    assert_eq!(
        lexemes("0005.foo"),
        vec![
            (TokenKind::Number, "0005".to_string()),
            (TokenKind::Punctuation, ".".to_string()),
            (TokenKind::Identifier, "foo".to_string()),
            (TokenKind::Eof, String::new()),
        ]
    );
    // Control: two dots after a leading-zero fraction give two fractions.
    assert_eq!(
        numbers("00.5.5"),
        vec![
            (TokenKind::Number, "00.5".to_string(), Some(0.5), 1, 1),
            (TokenKind::Number, ".5".to_string(), Some(0.5), 1, 5),
        ]
    );
}

#[test]
fn number_literal_decimal_2x_member_separator_is_a_dot() {
    // `1.5` is one literal; `1.foo` is the number 1, the separator dot and the
    // member name, with the identifier on the column after the dot.
    assert_eq!(
        scanned("1.5"),
        vec![
            (TokenKind::Number, "1.5".to_string(), Some(1.5), 1, 1),
            (TokenKind::Eof, String::new(), None, 1, 4),
        ]
    );
    assert_eq!(
        scanned("1.foo"),
        vec![
            (TokenKind::Number, "1".to_string(), Some(1.0), 1, 1),
            (TokenKind::Punctuation, ".".to_string(), None, 1, 2),
            (TokenKind::Identifier, "foo".to_string(), None, 1, 3),
            (TokenKind::Eof, String::new(), None, 1, 6),
        ]
    );
}

#[test]
fn number_literal_decimal_2x_member_separator_at_depth_zero_and_in_call() {
    let expected = vec![
        (TokenKind::Number, "1".to_string()),
        (TokenKind::Punctuation, ".".to_string()),
        (TokenKind::Identifier, "foo".to_string()),
        (TokenKind::Eof, String::new()),
    ];
    // Asserted unwrapped at depth 0, then again inside a call, so a paren
    // cannot shelter the split under mutation.
    assert_eq!(lexemes("1.foo"), expected);
    assert_eq!(
        lexemes("noise(seed: 1.foo)"),
        vec![
            (TokenKind::Identifier, "noise".to_string()),
            (TokenKind::Punctuation, "(".to_string()),
            (TokenKind::Identifier, "seed".to_string()),
            (TokenKind::Punctuation, ":".to_string()),
            (TokenKind::Number, "1".to_string()),
            (TokenKind::Punctuation, ".".to_string()),
            (TokenKind::Identifier, "foo".to_string()),
            (TokenKind::Punctuation, ")".to_string()),
            (TokenKind::Eof, String::new()),
        ]
    );
}

#[test]
fn number_literal_decimal_2x_fraction_then_member_separator() {
    // `0.5.foo` walks a member on the literal 0.5: the second dot never starts
    // a fraction because no digit follows it.
    assert_eq!(
        scanned("0.5.foo"),
        vec![
            (TokenKind::Number, "0.5".to_string(), Some(0.5), 1, 1),
            (TokenKind::Punctuation, ".".to_string(), None, 1, 4),
            (TokenKind::Identifier, "foo".to_string(), None, 1, 5),
            (TokenKind::Eof, String::new(), None, 1, 8),
        ]
    );
    assert_eq!(
        lexemes("0.5.foo"),
        vec![
            (TokenKind::Number, "0.5".to_string()),
            (TokenKind::Punctuation, ".".to_string()),
            (TokenKind::Identifier, "foo".to_string()),
            (TokenKind::Eof, String::new()),
        ],
        "the same split unwrapped at depth 0"
    );
}

#[test]
fn number_literal_decimal_2x_fraction_then_digit_member_controls() {
    // Control: a digit after the second dot starts a fresh fraction at its own
    // column, which is the branch the separator rules must not take.
    assert_eq!(
        numbers("0.5.25"),
        vec![
            (TokenKind::Number, "0.5".to_string(), Some(0.5), 1, 1),
            (TokenKind::Number, ".25".to_string(), Some(0.25), 1, 4),
        ]
    );
    // Control: two separators in a row stay two punctuation dots.
    assert_eq!(
        scanned("0.5..foo"),
        vec![
            (TokenKind::Number, "0.5".to_string(), Some(0.5), 1, 1),
            (TokenKind::Punctuation, ".".to_string(), None, 1, 4),
            (TokenKind::Punctuation, ".".to_string(), None, 1, 5),
            (TokenKind::Identifier, "foo".to_string(), None, 1, 6),
            (TokenKind::Eof, String::new(), None, 1, 9),
        ]
    );
    // Control: a digit, dot, digit run is one literal, not three tokens, which
    // is what makes `1.foo` discriminating rather than trivial.
    assert_eq!(
        lexemes("1.5"),
        vec![
            (TokenKind::Number, "1.5".to_string()),
            (TokenKind::Eof, String::new()),
        ]
    );
}
