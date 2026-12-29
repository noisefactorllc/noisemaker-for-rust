use super::{DslError, Location};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenKind {
    Keyword,
    Identifier,
    Surface,
    Number,
    String,
    Color,
    Punctuation,
    Operator,
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub lexeme: String,
    pub number_value: Option<f64>,
    pub string_value: Option<String>,
    pub source_name: String,
    pub line: usize,
    pub column: usize,
    pub index: usize,
}

impl Token {
    #[must_use]
    pub fn location(&self) -> Location {
        Location {
            source_name: self.source_name.clone(),
            line: self.line,
            column: self.column,
            index: self.index,
        }
    }
}

pub fn tokenize_dsl(source: &str, source_name: &str) -> Result<Vec<Token>, DslError> {
    // A leading byte-order mark is file encoding, not program text: skip it so
    // it neither becomes a token nor shifts the 1-based line and column.
    let index = if source.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let mut scanner = Scanner {
        source,
        source_name,
        index,
        line: 1,
        column: 1,
        tokens: Vec::new(),
    };
    scanner.scan()?;
    Ok(scanner.tokens)
}

struct Scanner<'a> {
    source: &'a str,
    source_name: &'a str,
    index: usize,
    line: usize,
    column: usize,
    tokens: Vec<Token>,
}

impl Scanner<'_> {
    fn scan(&mut self) -> Result<(), DslError> {
        while let Some(character) = self.peek(0) {
            if character.is_whitespace() {
                self.advance();
                continue;
            }
            if character == '/' && self.peek(1) == Some('/') {
                while self.peek(0).is_some_and(|character| character != '\n') {
                    self.advance();
                }
                continue;
            }
            if character == '/' && self.peek(1) == Some('*') {
                let location = self.location();
                self.advance();
                self.advance();
                while self.peek(0).is_some()
                    && !(self.peek(0) == Some('*') && self.peek(1) == Some('/'))
                {
                    self.advance();
                }
                if self.peek(0).is_none() {
                    return Err(DslError::new("L003: Unterminated block comment", &location));
                }
                self.advance();
                self.advance();
                continue;
            }
            let location = self.location();
            if character == '#' {
                // Upstream's hex literal is `#` plus 3, 6 or 8 hex digits, and
                // it must not run into an identifier: `#123g` is not a color
                // with a stray suffix, it is an invalid literal. Consume the
                // whole run of identifier characters, then validate the exact
                // digit count and the absence of any non-hex tail.
                let start = self.index;
                self.advance();
                let digits_start = self.index;
                while self
                    .peek(0)
                    .is_some_and(|character| character.is_ascii_hexdigit())
                {
                    self.advance();
                }
                let digits = self.index - digits_start;
                let tail = self
                    .peek(0)
                    .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_');
                if tail {
                    while self.peek(0).is_some_and(|character| {
                        character.is_ascii_alphanumeric() || character == '_'
                    }) {
                        self.advance();
                    }
                }
                if tail || !matches!(digits, 3 | 6 | 8) {
                    return Err(DslError::new(
                        format!(
                            "L001: Unexpected character '#' at line {} col {}",
                            location.line, location.column
                        ),
                        &location,
                    ));
                }
                let lexeme = &self.source[start..self.index];
                self.push(TokenKind::Color, lexeme.into(), None, None, &location);
                continue;
            }
            // A triple-quoted string (upstream `String ::= '\"\"\"' .* '\"\"\"'`) may span
            // lines. Upstream's lexer keeps its content raw, without escape
            // processing, and its unparser writes a multi-line string in this form.
            if character == '"' && self.peek(1) == Some('"') && self.peek(2) == Some('"') {
                let start = self.index;
                let rest = &self.source[self.index + 3..];
                let Some(offset) = rest.find("\"\"\"") else {
                    return Err(DslError::new("L002: Unterminated string", &location));
                };
                let value = rest[..offset].to_string();
                for _ in 0..3 {
                    self.advance();
                }
                for _ in rest[..offset].chars() {
                    self.advance();
                }
                for _ in 0..3 {
                    self.advance();
                }
                let lexeme = self.source[start..self.index].to_string();
                self.push(TokenKind::String, lexeme, None, Some(value), &location);
                continue;
            }
            // Canonical noisemaker 2.x closes a literal with the same quote that
            // opened it, single or double, and reports an open one as `L002`.
            if character == '"' || character == '\'' {
                let quote = character;
                let start = self.index;
                self.advance();
                while let Some(next) = self.peek(0) {
                    if next == quote {
                        break;
                    }
                    if next == '\n' {
                        return Err(DslError::new("L002: Unterminated string", &location));
                    }
                    self.advance();
                    if next == '\\' && self.advance().is_none() {
                        return Err(DslError::new("L002: Unterminated string", &location));
                    }
                }
                if self.peek(0).is_none() {
                    return Err(DslError::new("L002: Unterminated string", &location));
                }
                let raw = self.source[start + 1..self.index].to_string();
                self.advance();
                let lexeme = self.source[start..self.index].to_string();
                let value = decode_string_literal(&raw);
                self.push(TokenKind::String, lexeme, None, Some(value), &location);
                continue;
            }
            if character.is_ascii_digit()
                || (character == '.' && self.peek(1).is_some_and(|value| value.is_ascii_digit()))
            {
                let start = self.index;
                while self.peek(0).is_some_and(|value| value.is_ascii_digit()) {
                    self.advance();
                }
                // The fraction exists only when the dot is followed by a digit,
                // so `1.` is the number 1 plus a dot and `1.2.3` is 1.2 then .3.
                if self.peek(0) == Some('.')
                    && self.peek(1).is_some_and(|value| value.is_ascii_digit())
                {
                    self.advance();
                    while self.peek(0).is_some_and(|value| value.is_ascii_digit()) {
                        self.advance();
                    }
                }
                // There is no exponent grammar: `e` starts an identifier, so
                // `1e5` is the number 1 followed by the identifier `e5`.
                let lexeme = &self.source[start..self.index];
                let value = lexeme
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| DslError::new("Number out of range", &location))?;
                self.push(
                    TokenKind::Number,
                    lexeme.into(),
                    Some(value),
                    None,
                    &location,
                );
                continue;
            }
            if character.is_ascii_alphabetic() || character == '_' {
                let start = self.index;
                self.advance();
                while self
                    .peek(0)
                    .is_some_and(|value| value.is_ascii_alphanumeric() || value == '_')
                {
                    self.advance();
                }
                let lexeme = &self.source[start..self.index];
                let kind = if lexeme.starts_with('o')
                    && lexeme.len() > 1
                    && lexeme[1..].bytes().all(|byte| byte.is_ascii_digit())
                {
                    TokenKind::Surface
                } else if matches!(
                    lexeme,
                    "search" | "let" | "render" | "true" | "false" | "subchain"
                ) {
                    TokenKind::Keyword
                } else {
                    TokenKind::Identifier
                };
                self.push(kind, lexeme.into(), None, None, &location);
                continue;
            }
            if character == '=' && self.peek(1) == Some('>') {
                self.advance();
                self.advance();
                self.push(TokenKind::Punctuation, "=>".into(), None, None, &location);
                continue;
            }
            let kind = if "()[],.:=;{}".contains(character) {
                Some(TokenKind::Punctuation)
            } else if "+-*/%<>".contains(character) {
                Some(TokenKind::Operator)
            } else {
                None
            };
            if let Some(kind) = kind {
                self.advance();
                self.push(kind, character.to_string(), None, None, &location);
                continue;
            }
            return Err(DslError::new(
                format!(
                    "L001: Unexpected character '{}' at line {} col {}",
                    character, location.line, location.column
                ),
                &location,
            ));
        }
        let location = self.location();
        self.push(TokenKind::Eof, String::new(), None, None, &location);
        Ok(())
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.source[self.index..].chars().nth(offset)
    }
    fn advance(&mut self) -> Option<char> {
        let character = self.peek(0)?;
        self.index += character.len_utf8();
        if character == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(character)
    }
    fn location(&self) -> Location {
        Location {
            source_name: self.source_name.into(),
            line: self.line,
            column: self.column,
            index: self.index,
        }
    }
    fn push(
        &mut self,
        kind: TokenKind,
        lexeme: String,
        number_value: Option<f64>,
        string_value: Option<String>,
        location: &Location,
    ) {
        self.tokens.push(Token {
            kind,
            lexeme,
            number_value,
            string_value,
            source_name: location.source_name.clone(),
            line: location.line,
            column: location.column,
            index: location.index,
        });
    }
}

/// Decode the raw content of a DSL string literal.
///
/// The authority parses the raw content as JSON first, because hosts emit
/// device identity with `JSON.stringify`. When that parse fails, it decodes a
/// small escape set and keeps an unknown escape byte-for-byte, so a legacy
/// hand-authored identifier does not change.
fn decode_string_literal(raw: &str) -> String {
    if let Ok(decoded) = serde_json::from_str::<String>(&format!("\"{raw}\"")) {
        return decoded;
    }
    let characters: Vec<char> = raw.chars().collect();
    let mut decoded = String::new();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character != '\\' || index + 1 >= characters.len() {
            decoded.push(character);
            index += 1;
            continue;
        }
        let next = characters[index + 1];
        index += 2;
        if next == 'u' {
            let hex: String = characters.iter().skip(index).take(4).collect();
            let valid = hex.chars().count() == 4 && hex.chars().all(|c| c.is_ascii_hexdigit());
            if valid {
                if let Some(character) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                {
                    decoded.push(character);
                    index += 4;
                    continue;
                }
            }
            decoded.push_str("\\u");
            continue;
        }
        let escaped = match next {
            '\'' => Some('\''),
            '"' => Some('"'),
            '/' => Some('/'),
            '\\' => Some('\\'),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'b' => Some('\u{8}'),
            'f' => Some('\u{c}'),
            'v' => Some('\u{b}'),
            '0' => Some('\0'),
            _ => None,
        };
        match escaped {
            Some(character) => decoded.push(character),
            None => {
                decoded.push('\\');
                decoded.push(next);
            }
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    #[test]
    fn surface_reference_ends_at_a_non_identifier_character() {
        // A reference followed by an identifier character is one identifier,
        // not a surface reference and a trailing name.
        assert_eq!(kinds("o0x"), vec![TokenKind::Identifier, TokenKind::Eof]);
        assert_eq!(
            kinds("o0.x"),
            vec![
                TokenKind::Surface,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Eof,
            ]
        );
        assert_eq!(kinds("o0"), vec![TokenKind::Surface, TokenKind::Eof]);
    }

    #[test]
    fn escaped_line_break_continues_a_string() {
        let tokens = tokenize_dsl("\"a\\\nb\"", "<test>").expect("source tokenizes");
        assert_eq!(tokens[0].kind, TokenKind::String);
        // The authority keeps an escape it does not know byte-for-byte, so the
        // backslash and the line break both stay in the decoded value.
        assert_eq!(tokens[0].string_value.as_deref(), Some("a\\\nb"));
        assert_eq!(tokens[0].line, 1);
        assert_eq!(tokens[0].column, 1);
    }

    fn value_of(source: &str) -> String {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .first()
            .and_then(|token| token.string_value.clone())
            .expect("a string value")
    }

    #[test]
    fn string_escapes_decode_as_the_authority_decodes_them() {
        assert_eq!(value_of("\"a\\nb\""), "a\nb");
        assert_eq!(value_of("\"a\\rb\""), "a\rb");
        assert_eq!(value_of("\"a\\tb\""), "a\tb");
        assert_eq!(value_of("\"a\\bb\""), "a\u{8}b");
        assert_eq!(value_of("\"a\\fb\""), "a\u{c}b");
        assert_eq!(value_of("\"a\\vb\""), "a\u{b}b");
        assert_eq!(value_of("\"a\\0b\""), "a\0b");
        assert_eq!(value_of("\"a\\\\b\""), "a\\b");
        assert_eq!(value_of("\"a\\/b\""), "a/b");
        assert_eq!(value_of("\"a\\u0041b\""), "aAb");
        assert_eq!(value_of("\"a\\u00e9b\""), "a\u{e9}b");
    }

    #[test]
    fn unknown_string_escape_keeps_its_backslash() {
        assert_eq!(value_of("\"a\\qb\""), "a\\qb");
        assert_eq!(value_of("\"a\\u00zzb\""), "a\\u00zzb");
    }

    #[test]
    fn fallback_escape_map_matches_the_authority_on_mixed_input() {
        // JSON parsing fails on the unknown escape, so the fallback map runs
        // and it still decodes \uXXXX and \/ beside the preserved escape.
        assert_eq!(value_of("\"a\\u0041\\qb\""), "aA\\qb");
        assert_eq!(value_of("\"a\\/b\\qc\""), "a/b\\qc");
        assert_eq!(value_of("\"a\\q\\u0042\""), "a\\qB");
    }

    #[test]
    fn raw_line_break_ends_a_string_with_an_error() {
        assert!(tokenize_dsl("\"a\nb\"", "<test>").is_err());
    }

    fn positions(source: &str) -> Vec<(String, usize, usize)> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| (token.lexeme, token.line, token.column))
            .collect()
    }

    #[test]
    fn dsl_line_endings_lf_and_crlf_advance_accurate_lines() {
        // Only LF advances the line, so a CRLF pair is one line break and the
        // column keeps counting past the CR until the LF resets it.
        assert_eq!(
            positions("search synth\r\nseed 3\nnoise()"),
            vec![
                ("search".to_string(), 1, 1),
                ("synth".to_string(), 1, 8),
                ("seed".to_string(), 2, 1),
                ("3".to_string(), 2, 6),
                ("noise".to_string(), 3, 1),
                ("(".to_string(), 3, 6),
                (")".to_string(), 3, 7),
                (String::new(), 3, 8),
            ]
        );
        assert_eq!(
            positions("noise(\r\n)\r\n"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                (")".to_string(), 2, 1),
                (String::new(), 3, 1),
            ]
        );
        let plan = super::super::compile_dsl(
            "search synth\r\nseed 3\r\nnoise()\r\n.write(o0)\r\nrender(o0)\r\n",
            "crlf.dsl",
        )
        .expect("CRLF source compiles cleanly");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    }

    #[test]
    fn dsl_line_endings_cr_is_a_column_not_a_line() {
        // A bare CR is one character of the current line, not a line break.
        assert_eq!(
            positions("a\rb"),
            vec![
                ("a".to_string(), 1, 1),
                ("b".to_string(), 1, 3),
                (String::new(), 1, 4),
            ]
        );
        assert_eq!(
            positions("a\r\r\nb"),
            vec![
                ("a".to_string(), 1, 1),
                ("b".to_string(), 2, 1),
                (String::new(), 2, 2),
            ]
        );
        // A line comment runs to the next LF, so a CR inside it is comment text.
        assert_eq!(
            positions("// c\rb\nnoise()"),
            vec![
                ("noise".to_string(), 2, 1),
                ("(".to_string(), 2, 6),
                (")".to_string(), 2, 7),
                (String::new(), 2, 8),
            ]
        );
        assert_eq!(
            positions("// c\rd"),
            vec![(String::new(), 1, 7)],
            "a CR never terminates a line comment"
        );
    }

    #[test]
    fn cr_comment_cr_only_line_endings_keep_following_code() {
        // The comment runs through the bare CR to the LF, so the next line's
        // code still tokenizes and its line number is the second source line.
        assert_eq!(
            positions("// c\rnoise()\nseed 3\n"),
            vec![
                ("seed".to_string(), 2, 1),
                ("3".to_string(), 2, 6),
                (String::new(), 3, 1),
            ]
        );
        // A CR-terminated comment at EOF ends the file cleanly: no invented
        // line break and no trailing-code token.
        let tokens = tokenize_dsl("noise()\r// tail\r", "<test>")
            .expect("a CR-only source with a trailing comment tokenizes");
        assert_eq!(
            tokens
                .iter()
                .map(|token| (token.lexeme.as_str(), token.line))
                .collect::<Vec<_>>(),
            vec![("noise", 1), ("(", 1), (")", 1), ("", 1)]
        );
    }

    #[test]
    fn cr_comment_cr_only_line_endings_inside_block_comments_keep_following_code() {
        // The block comment spans the bare CR, so the code after `*/` survives
        // and stays on the same logical line; only LF advances the line.
        assert_eq!(
            positions("/* x\ry\n */seed 3\nnoise()"),
            vec![
                ("seed".to_string(), 2, 4),
                ("3".to_string(), 2, 9),
                ("noise".to_string(), 3, 1),
                ("(".to_string(), 3, 6),
                (")".to_string(), 3, 7),
                (String::new(), 3, 8),
            ]
        );
        let tokens = tokenize_dsl("/* a\rb */noise()\nseed 3", "<test>")
            .expect("a CR inside a block comment tokenizes");
        assert_eq!(
            tokens
                .iter()
                .map(|token| (token.lexeme.as_str(), token.line))
                .collect::<Vec<_>>(),
            vec![
                ("noise", 1),
                ("(", 1),
                (")", 1),
                ("seed", 2),
                ("3", 2),
                ("", 2),
            ]
        );
    }

    #[test]
    fn dsl_line_endings_crlf_diagnostic_positions() {
        // The CR stays in column 1 of its own line, so a token after a CRLF
        // reports the second source line, not a third.
        let error = super::super::compile_dsl(
            "search synth\r\nseed 3\r\nnotReal().write(o0)\r\n",
            "crlf.dsl",
        )
        .unwrap_err();
        assert_eq!((error.line, error.column), (3, 1), "{error}");
        let carriaged =
            super::super::compile_dsl("search synth\r\nseed 3\rnotReal().write(o0)\n", "cr.dsl")
                .unwrap_err();
        assert_eq!(
            (carriaged.line, carriaged.column),
            (2, 8),
            "a bare CR advances the column, not the line: {carriaged}"
        );
    }

    #[test]
    fn utf8_bom_2x_is_skipped_before_the_first_token() {
        // A byte-order mark opens a UTF-8 file; it is not part of the program
        // and does not consume a column, so `search` stays at line 1, column 1.
        assert_eq!(
            positions("\u{feff}search synth\nseed 3\nnoise()"),
            vec![
                ("search".to_string(), 1, 1),
                ("synth".to_string(), 1, 8),
                ("seed".to_string(), 2, 1),
                ("3".to_string(), 2, 6),
                ("noise".to_string(), 3, 1),
                ("(".to_string(), 3, 6),
                (")".to_string(), 3, 7),
                (String::new(), 3, 8),
            ]
        );
    }

    #[test]
    fn utf8_bom_2x_leaves_a_bom_only_source_empty() {
        assert_eq!(positions("\u{feff}"), vec![(String::new(), 1, 1)]);
        assert_eq!(positions("\u{feff}\n"), vec![(String::new(), 2, 1)]);
    }

    #[test]
    fn utf8_bom_2x_sits_beside_leading_whitespace() {
        // Whitespace between the BOM and the statement is still whitespace, and
        // its columns count from the start of the line, not from the BOM.
        assert_eq!(
            positions("\u{feff} \t search synth"),
            vec![
                ("search".to_string(), 1, 4),
                ("synth".to_string(), 1, 11),
                (String::new(), 1, 16),
            ]
        );
        assert_eq!(
            positions("\u{feff}\r\nsearch synth"),
            vec![
                ("search".to_string(), 2, 1),
                ("synth".to_string(), 2, 8),
                (String::new(), 2, 13),
            ]
        );
    }

    #[test]
    fn utf8_bom_2x_is_only_skipped_at_the_start() {
        // A BOM inside the program is not a byte-order mark; it stays an
        // unexpected character and the diagnostic points at it.
        let error = tokenize_dsl("search synth\n\u{feff}noise()", "<test>").unwrap_err();
        assert_eq!((error.line, error.column), (2, 1), "{error}");
        assert!(error.message.contains("Unexpected character"), "{error}");
    }

    #[test]
    fn dsl_line_endings_escaped_break_keeps_later_locations() {
        // An escaped LF inside a string still consumes a real source line, so
        // the token after the literal reports the following line.
        assert_eq!(
            positions("\"a\\\nb\"\r\nnoise()"),
            vec![
                ("\"a\\\nb\"".to_string(), 1, 1),
                ("noise".to_string(), 3, 1),
                ("(".to_string(), 3, 6),
                (")".to_string(), 3, 7),
                (String::new(), 3, 8),
            ]
        );
        // The escape swallows one character, so an escaped CR leaves the LF
        // raw; that matches the authority, which rejects a raw line break in a
        // string and anchors the diagnostic at the literal's opening quote.
        let error = tokenize_dsl("\"a\\\r\nb\"", "<test>").unwrap_err();
        assert_eq!((error.line, error.column), (1, 1), "{error}");
        assert!(error.message.contains("Unterminated string"), "{error}");
    }
}

/// A single-line `/*...*/` block comment is trivia: it must end the token
/// before it and start the token after it. Gluing the two neighbours into one
/// lexeme would turn `filter/*c*/feedback()` into a call on `filterfeedback`,
/// and would resolve `search synth, filter` to a namespace nobody declared.
#[cfg(test)]
mod block_comment_token_sep {
    use super::*;

    fn lexemes(source: &str) -> Vec<String> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| token.lexeme)
            .collect()
    }

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    fn positions(source: &str) -> Vec<(String, usize, usize)> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| (token.lexeme, token.line, token.column))
            .collect()
    }

    #[test]
    fn block_comment_token_sep_splits_adjacent_identifiers() {
        // The reported case: a namespace list where the comment sits directly
        // between the namespace name and the following name, with no space.
        assert_eq!(
            lexemes("search synth, filter/*c*/feedback()"),
            vec!["search", "synth", ",", "filter", "feedback", "(", ")", ""]
        );
        assert_eq!(
            kinds("search synth, filter/*c*/feedback()"),
            vec![
                TokenKind::Keyword,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Punctuation,
                TokenKind::Eof,
            ]
        );
        // An empty body and a doubled comment are both normal single-line
        // block comments, so they separate neighbours the same way.
        assert_eq!(lexemes("a/**/b"), vec!["a", "b", ""]);
        assert_eq!(lexemes("a/*c*//*d*/b"), vec!["a", "b", ""]);
    }

    #[test]
    fn block_comment_token_sep_does_not_join_or_drop_neighbours() {
        // Every adjacency keeps both sides and adds no token of its own.
        for (source, expected) in [
            (
                "noise/*c*/(seed: 1)",
                vec!["noise", "(", "seed", ":", "1", ")", ""],
            ),
            ("filter/*c*/feedback", vec!["filter", "feedback", ""]),
            ("o0/*c*/.x", vec!["o0", ".", "x", ""]),
            ("1/*c*/2", vec!["1", "2", ""]),
            ("#f80/*c*/;", vec!["#f80", ";", ""]),
            ("search/*c*/synth", vec!["search", "synth", ""]),
        ] {
            assert_eq!(lexemes(source), expected, "{source}");
        }
        // A keyword stays a keyword and a surface reference stays a surface
        // reference; separation does not re-merge either side.
        assert_eq!(
            kinds("search/*c*/synth"),
            vec![TokenKind::Keyword, TokenKind::Identifier, TokenKind::Eof]
        );
        assert_eq!(
            kinds("o0/*c*/.x"),
            vec![
                TokenKind::Surface,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn block_comment_token_sep_keeps_locations_after_the_comment() {
        // A single-line comment occupies its own columns, so the token after
        // `/*c*/` starts where the comment ended, not where the token before
        // it ended.
        assert_eq!(
            positions("search synth, filter/*c*/feedback()"),
            vec![
                ("search".to_string(), 1, 1),
                ("synth".to_string(), 1, 8),
                (",".to_string(), 1, 13),
                ("filter".to_string(), 1, 15),
                ("feedback".to_string(), 1, 26),
                ("(".to_string(), 1, 34),
                (")".to_string(), 1, 35),
                (String::new(), 1, 36),
            ]
        );
        // A comment that contains a line break still advances the line, and a
        // `//` inside it is comment text, not the start of a line comment.
        assert_eq!(
            positions("a/*x//y*/b"),
            vec![
                ("a".to_string(), 1, 1),
                ("b".to_string(), 1, 10),
                (String::new(), 1, 11),
            ]
        );
        assert_eq!(
            positions("a/* one\ntwo */b"),
            vec![
                ("a".to_string(), 1, 1),
                ("b".to_string(), 2, 7),
                (String::new(), 2, 8),
            ]
        );
        // A quoted `*/` inside a string is string content and must not close a
        // comment, so the tokens after the literal are unchanged.
        assert_eq!(
            lexemes("noise(\"/*x*/\").write(o0)"),
            vec![
                "noise",
                "(",
                "\"/*x*/\"",
                ")",
                ".",
                "write",
                "(",
                "o0",
                ")",
                ""
            ]
        );
    }

    #[test]
    fn block_comment_token_sep_program_compiles_to_two_effects() {
        // End to end: the comment separates `filter` from `feedback` and does
        // not fuse `.feedback()` into a different call, so the plan carries the
        // two effects the source names.
        let plan = super::super::compile_dsl(
            "search synth, filter\nnoise(seed: 1)/*c*/.feedback/*c*/()/*c*/.write/*c*/(o0)\nrender(o0)\n",
            "block-comment.dsl",
        )
        .expect("commented source compiles cleanly");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        let effects: Vec<&str> = plan.chains[0]
            .steps
            .iter()
            .filter_map(|step| match step {
                super::super::RenderStep::Effect { effect_id, .. } => Some(effect_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(effects, vec!["synth/noise", "filter/feedback"]);
    }
}

#[cfg(test)]
mod number_literals_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    // Kind, lexeme, numeric value (when any), line and column for every token.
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

    #[test]
    fn number_literals_2x_integers_and_decimals() {
        // The value is the parsed f64, not a prefix of the spelling, and the
        // offset of the EOF token is the width of the literal.
        for (source, lexeme, value) in [
            ("7", "7", 7.0),
            ("0.5", "0.5", 0.5),
            (".5", ".5", 0.5),
            (".25", ".25", 0.25),
            ("5.0", "5.0", 5.0),
            ("2.5", "2.5", 2.5),
            ("1.2", "1.2", 1.2),
        ] {
            let tokens = scanned(source);
            assert_eq!(
                tokens,
                vec![
                    (TokenKind::Number, lexeme.to_string(), Some(value), 1, 1),
                    (TokenKind::Eof, String::new(), None, 1, lexeme.len() + 1),
                ],
                "{source}"
            );
        }
    }

    #[test]
    fn number_literals_2x_locations_count_from_the_literal_start() {
        // A literal on a later line reports that line and the column where it
        // begins, so a diagnostic can point at the literal itself.
        let tokens = scanned("search synth\nseed 3\nnoise(scaleX: 2.5)");
        let number = tokens
            .iter()
            .find(|token| token.0 == TokenKind::Number && token.3 == 3)
            .expect("a number token on the third line");
        assert_eq!(
            number,
            &(TokenKind::Number, "2.5".to_string(), Some(2.5), 3, 15)
        );
        assert_eq!(
            tokens.last().map(|token| (token.3, token.4)),
            Some((3, 19)),
            "the EOF token sits just past the closing parenthesis"
        );
    }

    #[test]
    fn number_literals_2x_negative_and_chained_calls_keep_adjacent_tokens() {
        // A unary minus is its own operator token and never joins the literal,
        // and the number after it keeps its own value and column.
        assert_eq!(
            scanned("-1"),
            vec![
                (TokenKind::Operator, "-".to_string(), None, 1, 1),
                (TokenKind::Number, "1".to_string(), Some(1.0), 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 3),
            ]
        );
        assert_eq!(
            scanned("-2.5"),
            vec![
                (TokenKind::Operator, "-".to_string(), None, 1, 1),
                (TokenKind::Number, "2.5".to_string(), Some(2.5), 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 5),
            ]
        );
        // A method chain after a call keeps every punctuation token in place.
        let chained = scanned("noise().out(o0)");
        assert_eq!(
            chained
                .iter()
                .map(|token| (token.0, token.1.as_str(), token.4))
                .collect::<Vec<_>>(),
            vec![
                (TokenKind::Identifier, "noise", 1),
                (TokenKind::Punctuation, "(", 6),
                (TokenKind::Punctuation, ")", 7),
                (TokenKind::Punctuation, ".", 8),
                (TokenKind::Identifier, "out", 9),
                (TokenKind::Punctuation, "(", 12),
                (TokenKind::Surface, "o0", 13),
                (TokenKind::Punctuation, ")", 15),
                (TokenKind::Eof, "", 16),
            ],
            "a chain after a call never fuses the dot into a neighbour"
        );
        // The same holds when the argument is a negative literal: the minus
        // stays separate, and `)` and `.` still follow the number.
        let signed = scanned("noise(scaleX: -2.5).out(o0)");
        let tail: Vec<(&str, usize)> = signed
            .iter()
            .skip_while(|token| token.1 != "-")
            .map(|token| (token.1.as_str(), token.4))
            .collect();
        assert_eq!(
            tail,
            vec![
                ("-", 15),
                ("2.5", 16),
                (")", 19),
                (".", 20),
                ("out", 21),
                ("(", 24),
                ("o0", 25),
                (")", 27),
                ("", 28)
            ]
        );
    }

    #[test]
    fn number_literals_2x_exponent_letters_are_identifiers_not_errors() {
        // There is no exponent grammar in 2.x, so a dangling exponent is not a
        // number error: the number stops at its mantissa and `e` starts an
        // identifier, which the parser rejects later on its own column.
        for (source, lexemes) in [
            ("1e", vec!["1", "e"]),
            ("1e+", vec!["1", "e", "+"]),
            ("1e-", vec!["1", "e", "-"]),
            ("1E-", vec!["1", "E", "-"]),
        ] {
            let scanned_tokens = tokenize_dsl(source, "<test>").expect("source tokenizes");
            let found: Vec<&str> = scanned_tokens
                .iter()
                .map(|token| token.lexeme.as_str())
                .collect();
            assert_eq!(&found[..lexemes.len()], &lexemes[..], "{source}");
            assert_eq!(found.len(), lexemes.len() + 1, "{source}: one EOF token");
            assert_eq!(scanned_tokens[0].number_value, Some(1.0), "{source}");
            assert_eq!(scanned_tokens[1].kind, TokenKind::Identifier, "{source}");
            assert_eq!(scanned_tokens[1].number_value, None, "{source}");
            // The same source on a later line keeps the mantissa's column.
            let placed = format!("search synth\nnoise(scaleX: {source}).out(o0)");
            let tokens = tokenize_dsl(&placed, "<test>").expect("still lexes");
            let number = tokens
                .iter()
                .find(|token| token.kind == TokenKind::Number)
                .expect("a number on the second line");
            assert_eq!((number.line, number.column), (2, 15), "{source}");
        }
    }

    #[test]
    fn number_literals_2x_multi_dot_and_identifier_glued_numbers_split() {
        // `1.2.3` is two numbers: the second dot starts a fresh fraction, so no
        // truncated literal and no NaN. The split is deterministic.
        assert_eq!(
            scanned("1.2.3"),
            vec![
                (TokenKind::Number, "1.2".to_string(), Some(1.2), 1, 1),
                (TokenKind::Number, ".3".to_string(), Some(0.3), 1, 4),
                (TokenKind::Eof, String::new(), None, 1, 6),
            ]
        );
        // `0.5.foo` is a number, a dot and an identifier: the dot before a
        // letter never begins a fraction.
        assert_eq!(
            scanned("0.5.foo"),
            vec![
                (TokenKind::Number, "0.5".to_string(), Some(0.5), 1, 1),
                (TokenKind::Punctuation, ".".to_string(), None, 1, 4),
                (TokenKind::Identifier, "foo".to_string(), None, 1, 5),
                (TokenKind::Eof, String::new(), None, 1, 8),
            ]
        );
        // A digit run glued to letters is a number then an identifier, with the
        // identifier at the column right after the digits.
        assert_eq!(
            scanned("12abc"),
            vec![
                (TokenKind::Number, "12".to_string(), Some(12.0), 1, 1),
                (TokenKind::Identifier, "abc".to_string(), None, 1, 3),
                (TokenKind::Eof, String::new(), None, 1, 6),
            ]
        );
        // The exponent letter is an identifier start, so the mantissa stops
        // before it and the tail is a separate identifier.
        assert_eq!(
            scanned("1e5x"),
            vec![
                (TokenKind::Number, "1".to_string(), Some(1.0), 1, 1),
                (TokenKind::Identifier, "e5x".to_string(), None, 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 5),
            ]
        );
        // The neighbouring forms split the same way instead of hanging. In
        // `1..2` the first dot starts a fresh fraction, so the two numbers are
        // `1` and `.2` around a lone dot token.
        for (source, numbers) in [
            ("1..2", vec!["1", ".2"]),
            ("1.0.0", vec!["1.0", ".0"]),
            ("1.2.3", vec!["1.2", ".3"]),
        ] {
            let found: Vec<String> = tokenize_dsl(source, "<test>")
                .expect("source tokenizes")
                .into_iter()
                .filter(|token| token.kind == TokenKind::Number)
                .map(|token| token.lexeme)
                .collect();
            assert_eq!(found, numbers, "{source}");
        }
    }

    #[test]
    fn number_literals_2x_zero_and_leading_zero_spellings_keep_their_value() {
        // A zero mantissa and leading zeros are the decimal value they spell;
        // there is no octal reading and the lexeme stays exactly as written.
        for (source, lexeme, value) in [
            ("0", "0", 0.0),
            ("0.0", "0.0", 0.0),
            ("007", "007", 7.0),
            ("00.5", "00.5", 0.5),
        ] {
            assert_eq!(
                scanned(source),
                vec![
                    (TokenKind::Number, lexeme.to_string(), Some(value), 1, 1),
                    (TokenKind::Eof, String::new(), None, 1, lexeme.len() + 1),
                ],
                "{source}"
            );
        }
    }
}

// Focused edge cases for the dot in a number literal, checked as whole token
// streams against the canonical noisemaker 2.x lexer (lang/lexer.js). The dot
// only continues a literal when a digit follows it, and an exponent letter is
// always an identifier start.
#[cfg(test)]
mod number_literals_dot_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    // Kind, lexeme, and numeric value (when any) for every token, so the split
    // of a literal is asserted exactly and no stray token is ignored.
    fn stream(source: &str) -> Vec<(TokenKind, String, Option<f64>)> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| (token.kind, token.lexeme, token.number_value))
            .collect()
    }

    fn number(lexeme: &str, value: f64) -> (TokenKind, String, Option<f64>) {
        (TokenKind::Number, lexeme.to_string(), Some(value))
    }

    fn ident(lexeme: &str) -> (TokenKind, String, Option<f64>) {
        (TokenKind::Identifier, lexeme.to_string(), None)
    }

    fn dot() -> (TokenKind, String, Option<f64>) {
        (TokenKind::Punctuation, ".".to_string(), None)
    }

    fn eof() -> (TokenKind, String, Option<f64>) {
        (TokenKind::Eof, String::new(), None)
    }

    #[test]
    fn number_literals_dot_2x_leading_dot_float_is_one_number() {
        assert_eq!(
            stream(".5"),
            vec![number(".5", 0.5), eof()],
            "leading dot keeps one NUMBER"
        );
        assert_eq!(stream(".25"), vec![number(".25", 0.25), eof()]);
        // A second dot after a leading-dot literal starts a new fraction.
        assert_eq!(
            stream(".5.25"),
            vec![number(".5", 0.5), number(".25", 0.25), eof()]
        );
    }

    #[test]
    fn number_literals_dot_2x_trailing_dot_is_number_then_dot() {
        // A dot with no digit after it never belongs to the literal.
        assert_eq!(stream("1."), vec![number("1", 1.0), dot(), eof()]);
        // In chain position the same split is what the parser sees.
        assert_eq!(
            stream("1..2"),
            vec![number("1", 1.0), dot(), number(".2", 0.2), eof()]
        );
        assert_eq!(
            stream("1.)"),
            vec![
                number("1", 1.0),
                dot(),
                (TokenKind::Punctuation, ")".to_string(), None),
                eof()
            ]
        );
    }

    #[test]
    fn number_literals_dot_2x_multi_dot_splits_into_two_numbers() {
        // The version-directive reliance: `1.2.3` is `1.2` then `.3`.
        assert_eq!(
            stream("1.2.3"),
            vec![number("1.2", 1.2), number(".3", 0.3), eof()]
        );
        assert_eq!(
            stream("0.5.foo"),
            vec![number("0.5", 0.5), dot(), ident("foo"), eof()]
        );
    }

    #[test]
    fn number_literals_dot_2x_leading_zero_decimals_are_decimal() {
        // No octal reading and no error: leading zeros are decimal digits and
        // the lexeme keeps the spelling.
        assert_eq!(stream("007"), vec![number("007", 7.0), eof()]);
        assert_eq!(stream("00.5"), vec![number("00.5", 0.5), eof()]);
        assert_eq!(stream("0007.25"), vec![number("0007.25", 7.25), eof()]);
    }

    #[test]
    fn number_literals_dot_2x_exponent_letter_is_an_identifier() {
        // `e` is an identifier start, so it never joins the literal.
        assert_eq!(stream("1e5"), vec![number("1", 1.0), ident("e5"), eof()]);
        assert_eq!(
            stream("1.e5"),
            vec![number("1", 1.0), dot(), ident("e5"), eof()]
        );
        assert_eq!(
            stream("1.0e5"),
            vec![number("1.0", 1.0), ident("e5"), eof()]
        );
        assert_eq!(stream(".5e2"), vec![number(".5", 0.5), ident("e2"), eof()]);
    }
}

#[cfg(test)]
mod string_escapes_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    fn value_of(source: &str) -> String {
        let tokens = tokenize_dsl(source, "<test>").expect("source tokenizes");
        assert_eq!(tokens[0].kind, TokenKind::String);
        tokens[0].string_value.clone().expect("a string value")
    }

    #[test]
    fn string_escapes_2x_accept_escaped_quote_and_backslash() {
        assert_eq!(value_of("\"a\\\"b\""), "a\"b");
        assert_eq!(value_of("\"a\\\\b\""), "a\\b");
        assert_eq!(value_of("\"\\\"\""), "\"");
        assert_eq!(value_of("\"a\\\"b\\\"c\""), "a\"b\"c");
        // A doubled backslash does not escape the closing quote.
        assert_eq!(value_of("\"a\\\\\""), "a\\");
        assert_eq!(value_of("\"é\\\"ü\""), "é\"ü");
        // The lexeme keeps the source spelling, so a diagnostic can quote it.
        let tokens = tokenize_dsl("\"a\\\"b\"", "<test>").expect("source tokenizes");
        assert_eq!(tokens[0].lexeme, "\"a\\\"b\"");
    }

    #[test]
    fn string_escapes_2x_unterminated_at_eof_names_line_and_column() {
        let error = tokenize_dsl("search synth\nseed 3\nnoise(tag: \"ab", "<test>").unwrap_err();
        assert_eq!(error.message, "L002: Unterminated string");
        assert_eq!((error.line, error.column), (3, 12), "{error}");
        // A trailing backslash swallows the closing quote, so the string is open.
        let escaped = tokenize_dsl("noise(tag: \"a\\\"", "<test>").unwrap_err();
        assert_eq!(escaped.message, "L002: Unterminated string");
        assert_eq!((escaped.line, escaped.column), (1, 12), "{escaped}");
    }

    #[test]
    fn string_escapes_2x_standard_escapes_decode_to_exact_characters() {
        // Each canonical escape decodes to the one character it names, and the
        // surrounding text is untouched.
        for (source, expected) in [
            ("\"a\\nb\"", "a\nb"),
            ("\"a\\tb\"", "a\tb"),
            ("\"a\\rb\"", "a\rb"),
            ("\"a\\\\b\"", "a\\b"),
            ("\"a\\\"b\"", "a\"b"),
            ("\"a\\'b\"", "a'b"),
            ("\"\\n\\t\\r\\\\\\\"\\'\"", "\n\t\r\\\"'"),
        ] {
            assert_eq!(value_of(source), expected, "source {source:?}");
        }
        // The lexeme keeps the source spelling including both quotes, so a
        // decoded value can never be confused with the raw text.
        let tokens = tokenize_dsl("\"a\\nb\"", "<test>").expect("source tokenizes");
        assert_eq!(tokens[0].lexeme, "\"a\\nb\"");
        assert_eq!(tokens[0].kind, TokenKind::String);
        assert_eq!(tokens[1].kind, TokenKind::Eof);
    }

    #[test]
    fn string_escapes_2x_escaped_backslash_before_closing_quote_terminates() {
        // `\\` is one backslash, so the very next quote closes the literal and
        // is not swallowed into the string.
        let tokens = tokenize_dsl("\"foo\\\\\"", "<test>").expect("source tokenizes");
        assert_eq!(tokens[0].kind, TokenKind::String);
        assert_eq!(tokens[0].lexeme, "\"foo\\\\\"");
        assert_eq!(tokens[0].string_value.as_deref(), Some("foo\\"));
        assert_eq!(tokens[1].kind, TokenKind::Eof);
        // Beside following tokens in real source, the string still ends there.
        let kinds: Vec<TokenKind> =
            tokenize_dsl("search synth\nnoise(tag: \"a\\\\\").write(o0)\n", "<test>")
                .expect("source tokenizes")
                .into_iter()
                .map(|token| token.kind)
                .collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Keyword,
                TokenKind::Identifier,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::String,
                TokenKind::Punctuation,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Surface,
                TokenKind::Punctuation,
                TokenKind::Eof,
            ]
        );
        // And the parser reads the same value back.
        let program = super::super::parse_dsl(
            "search synth\nnoise(tag: \"a\\\\\").write(o0)\nrender(o0)\n",
            "<test>",
        )
        .expect("the source parses");
        let super::super::DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the first chain element is a call");
        };
        assert_eq!(
            call.args[0].value,
            super::super::DslValue::String("a\\".into())
        );
    }

    #[test]
    fn string_escapes_2x_utf8_survives_tokenizing_with_accurate_spans() {
        // A multi-byte literal keeps its characters, and the span that follows
        // counts characters for the column and bytes for the index.
        let source = "noise(tag: \"αβ🚀\").write(o0)";
        let tokens = tokenize_dsl(source, "<test>").expect("source tokenizes");
        let string = &tokens[4];
        assert_eq!(string.kind, TokenKind::String);
        assert_eq!(string.string_value.as_deref(), Some("αβ🚀"));
        assert_eq!((string.line, string.column, string.index), (1, 12, 11));
        let close = &tokens[5];
        assert_eq!(close.lexeme, ")");
        // The opening quote sits at column 12; three characters later the
        // closing quote is column 16 and `)` is column 17.
        assert_eq!((close.line, close.column), (1, 17));
        // Eleven bytes before the quote, `αβ` (4 bytes) and `🚀` (4 bytes) and
        // both quotes (2 bytes) put `)` at byte 21.
        assert_eq!(close.index, 21);
        assert_eq!(source.as_bytes()[close.index], b')');
    }

    #[test]
    fn string_escapes_2x_unicode_escapes_decode_to_exact_characters() {
        // `\uXXXX` decodes to the code point it names, including a `\uD83D\uDE80`
        // surrogate pair, which JSON joins into one character.
        assert_eq!(value_of("\"\\u0041\""), "A");
        assert_eq!(value_of("\"a\\u0041b\""), "aAb");
        assert_eq!(value_of("\"\\u00e9\""), "é");
        assert_eq!(value_of("\"\\uD83D\\uDE80\""), "\u{1F680}");
        assert_eq!(value_of("\"\\u0041\\u00e9\\u20AC\""), "Aé€");
        // A short or non-hex run is not a unicode escape and stays literal.
        assert_eq!(value_of("\"a\\u00b\""), "a\\u00b");
        assert_eq!(value_of("\"a\\uZZZZb\""), "a\\uZZZZb");
        // Raw multi-byte text beside a unicode escape is untouched.
        assert_eq!(value_of("\"α\\u0042🚀\""), "αB🚀");
    }

    #[test]
    fn string_escapes_2x_unicode_literal_keeps_spans_after_it_accurate() {
        // Multi-byte content changes the byte index but not the character
        // column, so tokens after the literal still point where they are.
        let source = "noise(tag: \"αβ🚀\")\nseed 3";
        let tokens = tokenize_dsl(source, "<test>").expect("source tokenizes");
        let string = &tokens[4];
        assert_eq!(string.string_value.as_deref(), Some("αβ🚀"));
        assert_eq!((string.line, string.column, string.index), (1, 12, 11));
        let seed = &tokens[6];
        assert_eq!(seed.lexeme, "seed");
        // `noise(tag: "` is 12 bytes, the literal 10 bytes (8 of them content),
        // so `)` is at 21, the newline at 22 and `seed` at 23.
        assert_eq!(source.as_bytes()[seed.index], b's');
        assert_eq!((seed.line, seed.column, seed.index), (2, 1, 23));
        let three = &tokens[7];
        assert_eq!(three.lexeme, "3");
        assert_eq!((three.line, three.column, three.index), (2, 6, 28));
        assert_eq!(source.as_bytes()[three.index], b'3');
    }

    #[test]
    fn string_escapes_2x_trailing_backslash_at_eof_is_a_clean_error() {
        // The literal runs out mid-escape: one error, no panic and no hang.
        for (source, column) in [("\"abc\\", 1), ("noise(tag: \"abc\\", 12)] {
            let error = tokenize_dsl(source, "<test>").expect_err("the string is open");
            assert_eq!(
                error.message, "L002: Unterminated string",
                "source {source:?}"
            );
            // The diagnostic points at the opening quote of the literal.
            assert_eq!(
                (error.line, error.column),
                (1, column),
                "source {source:?}: {error}"
            );
            assert_eq!(error.source_name, "<test>", "{error}");
        }
        // The parser and compiler report the same single error, not a panic.
        let parsed = super::super::parse_dsl("search synth\nnoise(tag: \"abc\\", "<test>")
            .expect_err("the string is open");
        assert_eq!(parsed.message, "L002: Unterminated string");
        assert_eq!((parsed.line, parsed.column), (2, 12), "{parsed}");
        assert!(super::super::compile_dsl("search synth\nnoise(tag: \"abc\\", "<test>").is_err());
    }

    #[test]
    fn string_escapes_2x_unescaped_newline_names_line_and_column() {
        let error = tokenize_dsl("search synth\nnoise(tag: \"ab\ncd\")", "<test>").unwrap_err();
        assert_eq!(error.message, "L002: Unterminated string");
        assert_eq!((error.line, error.column), (2, 12), "{error}");
        // The diagnostic is one error and the lexer does not panic: the same
        // source through the parser returns the same location.
        let parsed =
            super::super::parse_dsl("search synth\nnoise(tag: \"ab\ncd\")", "<test>").unwrap_err();
        assert_eq!((parsed.line, parsed.column), (2, 12), "{parsed}");
        // An escaped line break is not an unescaped one and keeps the string.
        let ok = tokenize_dsl("noise(tag: \"a\\\nb\")", "<test>").expect("source tokenizes");
        assert_eq!(ok[4].string_value.as_deref(), Some("a\\\nb"));
    }
}

#[cfg(test)]
mod utf8_bom_parity_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    // Kind, line and column of every token, including the EOF token. Byte
    // offsets are excluded on purpose: a leading BOM shifts them by three bytes
    // while the reported positions must not move at all.
    fn shape(source: &str) -> Vec<(TokenKind, usize, usize)> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| (token.kind, token.line, token.column))
            .collect()
    }

    fn bommed(source: &str) -> String {
        format!("\u{feff}{source}")
    }

    #[test]
    fn utf8_bom_2x_matches_a_bom_free_opening_comment_or_directive() {
        // A BOM directly before `search`, before a block comment and before a
        // line comment all leave the same token positions as BOM-free source.
        for source in [
            "search synth\nseed 3\nnoise()\n",
            "/* lead */ search synth\nnoise()\n",
            "/*lead*/search synth\nnoise()\n",
            "// lead\nsearch synth\nnoise()\n",
            "shaders 1\nsearch synth\nnoise().write(o0)\nrender(o0)\n",
            "search synth\nseed 7\ngamut p3\nmigration 2\nnoise().write(o0)\nrender(o0)\n",
            "search synth\nlet saved = noise(seed: 64)\nsaved.write(o0)\nrender(o0)\n",
            "\r\nsearch synth\nnoise()\n",
        ] {
            assert_eq!(shape(&bommed(source)), shape(source), "source {source:?}");
        }
        // Anchored once so the intent is readable: the BOM consumes no column.
        assert_eq!(
            shape("\u{feff}/* lead */ search synth\n"),
            vec![
                (TokenKind::Keyword, 1, 12),
                (TokenKind::Identifier, 1, 19),
                (TokenKind::Eof, 2, 1),
            ]
        );
    }

    #[test]
    fn utf8_bom_2x_inside_a_string_is_string_content() {
        // A BOM inside a quoted literal is data: it stays in the value exactly
        // once whether it is written raw or as the `\uFEFF` escape.
        let raw = tokenize_dsl("\"a\u{feff}b\"", "<test>").expect("raw BOM literal tokenizes");
        assert_eq!(raw[0].kind, TokenKind::String);
        assert_eq!(raw[0].lexeme, "\"a\u{feff}b\"");
        assert_eq!(raw[0].string_value.as_deref(), Some("a\u{feff}b"));
        let escaped = tokenize_dsl("\"a\\uFEFFb\"", "<test>").expect("escaped BOM tokenizes");
        assert_eq!(escaped[0].string_value.as_deref(), Some("a\u{feff}b"));
        // A triple-quoted literal keeps the BOM as well.
        let triple = tokenize_dsl("\"\"\"x\u{feff}y\"\"\"", "<test>").expect("triple quoted");
        assert_eq!(triple[0].string_value.as_deref(), Some("x\u{feff}y"));
        // A BOM after the opening quote of an otherwise BOM-free file is content,
        // not a byte-order mark, so no leading-only stripping reaches it.
        let trailing = tokenize_dsl("search synth\nnoise(tag: \"\u{feff}\")", "<test>")
            .expect("a BOM-only literal tokenizes");
        let value = trailing
            .iter()
            .find(|token| token.kind == TokenKind::String)
            .and_then(|token| token.string_value.clone());
        assert_eq!(value.as_deref(), Some("\u{feff}"));
    }

    #[test]
    fn utf8_bom_2x_stray_outside_a_string_is_a_located_error() {
        // Not leading and not inside a string: the lexer stops at the BOM with
        // one diagnostic that points at it. No panic and no infinite loop.
        for (source, line, column, index) in [
            ("search synth\n\u{feff}noise()\n", 2, 1, 13),
            (
                "\u{feff}search synth\nnoise()\u{feff}.write(o0)\n",
                2,
                8,
                23,
            ),
            ("search synth\nnoise()\u{feff}", 2, 8, 20),
            // Only the single leading BOM is stripped, so the second is stray.
            ("\u{feff}\u{feff}search synth\n", 1, 1, 3),
        ] {
            let error = tokenize_dsl(source, "<test>").expect_err("a stray BOM is an error");
            assert_eq!(
                (error.line, error.column, error.index),
                (line, column, index),
                "source {source:?}: {error}"
            );
            assert_eq!(
                error.message,
                format!("L001: Unexpected character '\u{feff}' at line {line} col {column}"),
                "{error}"
            );
            assert_eq!(error.source_name, "<test>", "{error}");
        }
    }
}

/// Reserved words are matched by whole lexeme and exact case. Only `search`,
/// `let`, `render`, `true`, `false` and `subchain` carry `TokenKind::Keyword`;
/// `write`, `write3d`, `if`, `elif`, `else`, `break`, `continue` and `return`
/// are recognized by their lexeme elsewhere and stay `Identifier` tokens here.
/// These tests pin that boundary: whole word, exact case, no prefix-splitting.
#[cfg(test)]
mod reserved_word_boundaries_2x_tests {
    use super::{Token, TokenKind, tokenize_dsl};

    fn tokens(source: &str) -> Vec<Token> {
        tokenize_dsl(source, "<test>").expect("source tokenizes")
    }

    /// Every token except the EOF sentinel, as (kind, lexeme).
    fn parts(source: &str) -> Vec<(TokenKind, String)> {
        tokens(source)
            .into_iter()
            .filter(|token| token.kind != TokenKind::Eof)
            .map(|token| (token.kind, token.lexeme))
            .collect()
    }

    #[test]
    fn reserved_word_boundaries_2x_structural_words_are_keywords() {
        // The six words the lexer classifies itself, each on its own.
        for word in ["search", "let", "render", "true", "false", "subchain"] {
            assert_eq!(
                parts(word),
                vec![(TokenKind::Keyword, word.to_string())],
                "{word}"
            );
        }
    }

    #[test]
    fn reserved_word_boundaries_2x_contextual_words_are_single_identifiers() {
        // These words are reserved in the grammar, not in the token kind: the
        // parser dispatches on the lexeme, so the token stays an identifier and
        // every word is one token with no suffix split.
        for word in [
            "write", "write3d", "if", "elif", "else", "break", "continue", "return",
        ] {
            assert_eq!(
                parts(word),
                vec![(TokenKind::Identifier, word.to_string())],
                "{word}"
            );
        }
        // In place they keep that kind: `write` after `.` is one identifier,
        // which is what lets the parser accept it as a call name.
        assert_eq!(
            parts("noise().write(o0)"),
            vec![
                (TokenKind::Identifier, "noise".to_string()),
                (TokenKind::Punctuation, "(".to_string()),
                (TokenKind::Punctuation, ")".to_string()),
                (TokenKind::Punctuation, ".".to_string()),
                (TokenKind::Identifier, "write".to_string()),
                (TokenKind::Punctuation, "(".to_string()),
                (TokenKind::Surface, "o0".to_string()),
                (TokenKind::Punctuation, ")".to_string()),
            ]
        );
    }

    #[test]
    fn reserved_word_boundaries_2x_keyword_prefix_identifiers_stay_whole() {
        // A reserved word used as a prefix is one identifier: no keyword token
        // plus suffix, and no truncation of the lexeme.
        for identifier in [
            "trueValue",
            "falsehood",
            "searchPath",
            "let_1",
            "renderTarget",
            "writeMode",
            "write3dMode",
            "subchainName",
            "if_cond",
            "elif_cond",
            "elsewhere",
            "breaking",
            "continued",
            "returnVal",
        ] {
            assert_eq!(
                parts(identifier),
                vec![(TokenKind::Identifier, identifier.to_string())],
                "{identifier}"
            );
        }
        // Side by side the boundary is visible in one token list.
        assert_eq!(
            parts("let let_1"),
            vec![
                (TokenKind::Keyword, "let".to_string()),
                (TokenKind::Identifier, "let_1".to_string()),
            ]
        );
        assert_eq!(
            parts("true trueValue"),
            vec![
                (TokenKind::Keyword, "true".to_string()),
                (TokenKind::Identifier, "trueValue".to_string()),
            ]
        );
    }

    #[test]
    fn reserved_word_boundaries_2x_matching_is_case_sensitive() {
        for identifier in ["TRUE", "FALSE", "True", "False", "Search", "Let", "Render"] {
            assert_eq!(
                parts(identifier),
                vec![(TokenKind::Identifier, identifier.to_string())],
                "{identifier}"
            );
        }
        // Mixed case does not become a keyword beside a real keyword either.
        assert_eq!(
            parts("let Value = TRUE"),
            vec![
                (TokenKind::Keyword, "let".to_string()),
                (TokenKind::Identifier, "Value".to_string()),
                (TokenKind::Punctuation, "=".to_string()),
                (TokenKind::Identifier, "TRUE".to_string()),
            ]
        );
    }
}

#[cfg(test)]
mod comment_boundaries_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    // (lexeme, line, column) for every token, EOF included.
    fn positions(source: &str) -> Vec<(String, usize, usize)> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| (token.lexeme, token.line, token.column))
            .collect()
    }

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    fn error(source: &str) -> (String, usize, usize, usize) {
        let error = tokenize_dsl(source, "<test>").expect_err("source must not tokenize");
        (error.message.clone(), error.line, error.column, error.index)
    }

    #[test]
    fn comment_boundaries_2x_line_comment_between_positional_arguments() {
        // The comment swallows the rest of line one, so `2` and the closing
        // paren land on line two at their true columns; both arguments survive.
        assert_eq!(
            positions("noise(1, // c\n 2)"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("1".to_string(), 1, 7),
                (",".to_string(), 1, 8),
                ("2".to_string(), 2, 2),
                (")".to_string(), 2, 3),
                (String::new(), 2, 4),
            ]
        );
    }

    #[test]
    fn comment_boundaries_2x_line_comment_between_named_arguments() {
        assert_eq!(
            positions("noise(seed: 3, // c\n octaves: 2)"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("seed".to_string(), 1, 7),
                (":".to_string(), 1, 11),
                ("3".to_string(), 1, 13),
                (",".to_string(), 1, 14),
                ("octaves".to_string(), 2, 2),
                (":".to_string(), 2, 9),
                ("2".to_string(), 2, 11),
                (")".to_string(), 2, 12),
                (String::new(), 2, 13),
            ]
        );
    }

    #[test]
    fn comment_boundaries_2x_line_comment_before_the_closing_paren() {
        // A comment as the last thing before `)` adds no token and does not
        // move the paren off its own line one column.
        assert_eq!(
            positions("noise(seed: 3 // c\n)"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("seed".to_string(), 1, 7),
                (":".to_string(), 1, 11),
                ("3".to_string(), 1, 13),
                (")".to_string(), 2, 1),
                (String::new(), 2, 2),
            ]
        );
        // The whole argument list may be comments only: that is an empty list,
        // not a stray token.
        assert_eq!(
            kinds("noise(// c\n)"),
            vec![
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Punctuation,
                TokenKind::Eof,
            ]
        );
        assert_eq!(
            kinds("noise(/* c */)"),
            vec![
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Punctuation,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn comment_boundaries_2x_block_comment_inside_an_argument_list() {
        // A single-line block comment is transparent: the next value keeps the
        // column where the comment ended.
        assert_eq!(
            positions("noise(1, /* c */ 2)"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("1".to_string(), 1, 7),
                (",".to_string(), 1, 8),
                ("2".to_string(), 1, 18),
                (")".to_string(), 1, 19),
                (String::new(), 1, 20),
            ]
        );
        // A block comment that spans a line advance the line counter for the
        // token after it, exactly as raw source would.
        assert_eq!(
            positions("noise(1, /* x\ny */ 2)"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("1".to_string(), 1, 7),
                (",".to_string(), 1, 8),
                ("2".to_string(), 2, 6),
                (")".to_string(), 2, 7),
                (String::new(), 2, 8),
            ]
        );
        // A comment between the name and its colon does not fuse them either.
        assert_eq!(
            kinds("noise(seed/*c*/: 3)"),
            vec![
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Number,
                TokenKind::Punctuation,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn comment_boundaries_2x_trailing_line_comment_at_eof_without_newline() {
        // The comment runs to end of input with no newline; the token before it
        // is kept and the stream still ends in exactly one EOF token.
        assert_eq!(
            positions("noise().write(o0) // tail"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                (")".to_string(), 1, 7),
                (".".to_string(), 1, 8),
                ("write".to_string(), 1, 9),
                ("(".to_string(), 1, 14),
                ("o0".to_string(), 1, 15),
                (")".to_string(), 1, 17),
                (String::new(), 1, 26),
            ]
        );
        assert_eq!(
            positions("x//"),
            vec![("x".to_string(), 1, 1), (String::new(), 1, 4)]
        );
        // A comment alone is an empty program, not an error and not a token.
        assert_eq!(positions("//only"), vec![(String::new(), 1, 7)]);
        assert_eq!(positions("//"), vec![(String::new(), 1, 3)]);
    }

    #[test]
    fn comment_boundaries_2x_trailing_block_comment_at_eof_without_newline() {
        // A comment closed exactly at end of input is complete.
        assert_eq!(
            kinds("noise().write(o0)/* tail */"),
            vec![
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Punctuation,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Surface,
                TokenKind::Punctuation,
                TokenKind::Eof,
            ]
        );
        assert_eq!(positions("/* tail */"), vec![(String::new(), 1, 11)]);
        // A block comment spanning lines to EOF still advances the EOF line.
        assert_eq!(
            positions("noise()/*a\nb*/"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                (")".to_string(), 1, 7),
                (String::new(), 2, 4),
            ]
        );
    }

    #[test]
    fn comment_boundaries_2x_unterminated_block_comment_at_eof_is_located() {
        // The opener is the anchor, so the error names the `/*` line/column/byte
        // index and never falls back to a silent EOF.
        for (source, line, column, index) in [
            ("noise(1, /* open", 1, 10, 9),
            ("x/*", 1, 2, 1),
            ("search synth\nnoise()\n/* open", 3, 1, 21),
            ("noise(/*", 1, 7, 6),
        ] {
            let (message, got_line, got_column, got_index) = error(source);
            assert_eq!(
                message, "L003: Unterminated block comment",
                "{source:?} message"
            );
            assert_eq!(
                (got_line, got_column, got_index),
                (line, column, index),
                "{source:?}"
            );
        }
    }

    #[test]
    fn comment_boundaries_2x_slashes_inside_strings_stay_string_text() {
        // `//` and `/*` inside a quoted literal are content, so the call keeps
        // its string argument and the `)` after it, and a comment that follows
        // the literal is still a comment.
        assert_eq!(
            positions("noise(\"//not a comment\")"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("\"//not a comment\"".to_string(), 1, 7),
                (")".to_string(), 1, 24),
                (String::new(), 1, 25),
            ]
        );
        assert_eq!(
            positions("noise(\"/*not a comment*/\")"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("\"/*not a comment*/\"".to_string(), 1, 7),
                (")".to_string(), 1, 26),
                (String::new(), 1, 27),
            ]
        );
        // A quoted opener never starts a comment and a quoted closer never ends
        // one: the block comment after the literal is scanned as a comment.
        assert_eq!(
            positions("noise(\"a/*\")/*x*/"),
            vec![
                ("noise".to_string(), 1, 1),
                ("(".to_string(), 1, 6),
                ("\"a/*\"".to_string(), 1, 7),
                (")".to_string(), 1, 12),
                (String::new(), 1, 18),
            ]
        );
        // The line counter after a literal containing slashes is unchanged.
        assert_eq!(
            positions("let s = \"/*\"\nnoise()"),
            vec![
                ("let".to_string(), 1, 1),
                ("s".to_string(), 1, 5),
                ("=".to_string(), 1, 7),
                ("\"/*\"".to_string(), 1, 9),
                ("noise".to_string(), 2, 1),
                ("(".to_string(), 2, 6),
                (")".to_string(), 2, 7),
                (String::new(), 2, 8),
            ]
        );
    }
}

/// Canonical noisemaker 2.x `lexer.js` accepts a hex color only as `#` plus 3,
/// 6 or 8 hex digits, and only when no identifier character follows the last
/// digit. Every other `#` form is the lexer diagnostic `L001` anchored on the
/// `#`. These tests pin both halves of that contract.
#[cfg(test)]
mod hex_color_literals_2x {
    use super::{TokenKind, tokenize_dsl};

    fn color_lexemes(source: &str) -> Vec<String> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .filter(|token| token.kind == TokenKind::Color)
            .map(|token| token.lexeme)
            .collect()
    }

    #[test]
    fn hex_color_literals_2x_valid_lengths_are_single_color_tokens() {
        // 4, 7 and 9 characters including the `#`; mixed case is preserved.
        for literal in ["#fff", "#123456", "#12345678", "#aBc", "#AbCdEf09"] {
            let tokens = tokenize_dsl(literal, "<test>").expect("literal tokenizes");
            assert_eq!(tokens.len(), 2, "{literal}: one color plus EOF");
            assert_eq!(
                (tokens[0].kind, tokens[0].lexeme.as_str()),
                (TokenKind::Color, literal),
                "{literal}"
            );
            assert_eq!(
                (tokens[0].line, tokens[0].column, tokens[0].index),
                (1, 1, 0),
                "{literal}"
            );
            assert_eq!(tokens[1].kind, TokenKind::Eof, "{literal}");
            assert_eq!(
                color_lexemes(literal),
                vec![literal.to_string()],
                "{literal}"
            );
        }
    }

    #[test]
    fn hex_color_literals_2x_stop_before_a_non_identifier_character() {
        // The literal ends at the first character that cannot continue an
        // identifier, so a following `)`, space or `;` keeps its own token.
        for source in [
            "solid(color:#fff).write(o0)",
            "noise(tint:#123456)",
            "let c = #12345678;",
            "#aBc #AbCdEf09",
        ] {
            let tokens = tokenize_dsl(source, "<test>").expect("source tokenizes");
            let colors: Vec<&str> = tokens
                .iter()
                .filter(|token| token.kind == TokenKind::Color)
                .map(|token| token.lexeme.as_str())
                .collect();
            assert!(!colors.is_empty(), "{source}");
            for lexeme in colors {
                assert!(
                    matches!(lexeme.len(), 4 | 7 | 9),
                    "{source}: {lexeme:?} keeps its exact width"
                );
            }
        }
        assert_eq!(
            color_lexemes("#fff)"),
            vec!["#fff".to_string()],
            "a closing parenthesis never joins the literal"
        );
    }

    #[test]
    fn hex_color_literals_2x_invalid_forms_raise_l001() {
        // Every form outside the three exact lengths, and every form whose
        // digit run runs into an identifier character, is a lexer error.
        for source in [
            "#",
            "#1",
            "#12",
            "#1234",
            "#12345",
            "#1234567",
            "#123456789",
            "#ggg",
            "#123g",
            "#123456z",
            "#123_",
        ] {
            let error = tokenize_dsl(source, "<test>").expect_err("not a color");
            assert_eq!(
                error.message, "L001: Unexpected character '#' at line 1 col 1",
                "{source:?}"
            );
            assert_eq!(
                (
                    error.source_name.as_str(),
                    error.line,
                    error.column,
                    error.index
                ),
                ("<test>", 1, 1, 0),
                "{source:?}"
            );
        }
    }

    #[test]
    fn hex_color_literals_2x_l001_location_follows_the_hash() {
        // The diagnostic is anchored on the `#`, not on the stray suffix.
        for (source, line, column, index) in [
            ("search synth\nsolid(color: #12).write(o0)", 2, 14, 26),
            ("noise()\n#1234567", 2, 1, 8),
        ] {
            let error = tokenize_dsl(source, "<test>").expect_err("not a color");
            assert_eq!(
                (error.line, error.column, error.index),
                (line, column, index),
                "{source:?}: {error}"
            );
            assert_eq!(
                error.message,
                format!("L001: Unexpected character '#' at line {line} col {column}"),
                "{source:?}"
            );
        }
    }
}

/// Canonical noisemaker 2.x (`shaders/src/lang/lexer.js`) reports an unterminated
/// block comment as `L003` and an unterminated literal as `L002`, both anchored
/// at the opening character. These tests pin the code on every quote style.
#[cfg(test)]
mod unterminated_l002_l003_tests {
    use super::tokenize_dsl;

    fn diagnostic(source: &str) -> (String, usize, usize) {
        let error = tokenize_dsl(source, "<test>").expect_err(source);
        (error.message, error.line, error.column)
    }

    #[test]
    fn unterminated_l002_l003_block_comment_is_l003_at_the_opener() {
        for (source, line, column) in [
            ("/* open", 1, 1),
            ("x/*", 1, 2),
            ("search synth\nnoise()\n/* open", 3, 1),
            ("noise(1, /* open", 1, 10),
        ] {
            let (message, got_line, got_column) = diagnostic(source);
            assert_eq!(message, "L003: Unterminated block comment", "{source:?}");
            assert_eq!((got_line, got_column), (line, column), "{source:?}");
        }
    }

    #[test]
    fn unterminated_l002_l003_strings_are_l002_at_the_opening_quote() {
        for (source, line, column) in [
            ("search synth\nnoise(tag: \"ab", 2, 12),
            ("search synth\nnoise(tag: \"ab\ncd\")", 2, 12),
            ("search synth\nnoise(tag: 'ab", 2, 12),
            ("search synth\nnoise(tag: 'ab\ncd')", 2, 12),
            ("search synth\nsolid(text: \"\"\"open\n", 2, 13),
        ] {
            let (message, got_line, got_column) = diagnostic(source);
            assert_eq!(message, "L002: Unterminated string", "{source:?}");
            assert_eq!((got_line, got_column), (line, column), "{source:?}");
        }
    }

    #[test]
    fn unterminated_l002_l003_closed_literals_keep_tokenizing() {
        // The codes are only for open literals: a closed one of either quote
        // still scans to a `String` token with the same value.
        for source in ["noise(tag: \"ab\")", "noise(tag: 'ab')"] {
            let tokens = tokenize_dsl(source, "<test>").expect(source);
            let string = tokens
                .iter()
                .find(|token| token.kind == super::TokenKind::String)
                .expect(source);
            assert_eq!(string.string_value.as_deref(), Some("ab"), "{source:?}");
        }
    }
}

/// Parity checks on the literal shapes the DSL lexer accepts, following the
/// canonical `shaders/src/lang/lexer.js` rules: a single-line literal in either
/// quote style, an open one reported as `L002` at its opening quote, and the
/// multi-line `"""..."""` form whose content stays raw. `74d20168` covers the
/// escape map; these tests pin the delimiters, the escaped line break and the
/// `L002` span, and hold the token shape the parser depends on.
#[cfg(test)]
mod string_literal_lexing_2x_tests {
    use super::{Token, TokenKind, tokenize_dsl};

    fn lex(source: &str) -> Vec<Token> {
        tokenize_dsl(source, "<test>").expect("source tokenizes")
    }

    fn value_of(source: &str) -> String {
        let tokens = lex(source);
        assert_eq!(tokens[0].kind, TokenKind::String, "source {source:?}");
        tokens[0].string_value.clone().expect("a string value")
    }

    /// Message plus 1-based line/column and byte index of the single failure.
    fn diagnostic(source: &str) -> (String, usize, usize, usize) {
        let error = tokenize_dsl(source, "<test>").expect_err("the source is rejected");
        assert_eq!(error.source_name, "<test>", "source {source:?}");
        (error.message, error.line, error.column, error.index)
    }

    #[test]
    fn string_literal_lexing_2x_quote_escapes_do_not_close_the_literal() {
        // Each style closes only on its own delimiter, so an escaped quote and
        // an escaped apostrophe are content rather than terminators.
        assert_eq!(value_of(r#""a\"b""#), "a\"b");
        assert_eq!(value_of(r#"'a\'b'"#), "a'b");
        assert_eq!(value_of(r#""\"\\""#), "\"\\");
        // A quote of the other style needs no escape at all.
        assert_eq!(value_of(r#"'a"b'"#), "a\"b");
        assert_eq!(value_of(r#""a'b""#), "a'b");
        assert_eq!(value_of(r#""\x27""#), r"\x27");
        // The empty literal of either style is one empty string token.
        assert_eq!(value_of(r#""""#), "");
        assert_eq!(value_of("''"), "");
    }

    #[test]
    fn string_literal_lexing_2x_escaped_lf_continues_the_literal() {
        // The escape swallows one character, so an escaped LF never ends the
        // literal and the following token lands on the line after the break.
        let tokens = lex("\"a\\\nb\"\nnoise()");
        assert_eq!((tokens[0].line, tokens[0].column), (1, 1));
        assert_eq!(tokens[0].string_value.as_deref(), Some("a\\\nb"));
        assert_eq!((tokens[1].lexeme.as_str(), tokens[1].line), ("noise", 3));
        // `\<CR><LF>` escapes only the CR, so the raw LF that follows still
        // ends the literal and is reported at the opening quote.
        for (source, index) in [("\"a\\\r\nb\"", 0), ("noise(tag: \"a\\\r\nb\")", 11)] {
            let (message, line, column, got) = diagnostic(source);
            assert_eq!(message, "L002: Unterminated string", "source {source:?}");
            assert_eq!((line, got), (1, index), "source {source:?}");
            assert_eq!(column, index + 1, "source {source:?}");
        }
    }

    #[test]
    fn string_literal_lexing_2x_open_quoted_strings_are_l002_at_the_opener() {
        // End of input, a dangling escape and a raw line break all fail once,
        // for both styles, at the quote that opened the literal.
        for source in [
            "\"",
            "\"ab",
            "\"ab\\",
            "\"ab\ncd\"",
            "\"ab\r\ncd\"",
            "'",
            "'ab",
            "'ab\\",
            "'ab\ncd'",
            "'ab\r\ncd'",
        ] {
            let (message, line, column, index) = diagnostic(source);
            assert_eq!(message, "L002: Unterminated string", "source {source:?}");
            assert_eq!((line, column, index), (1, 1, 0), "source {source:?}");
        }
        // Inside a call the quote is the anchor, not the call, and a later
        // source line reports that line with the column of its own quote.
        let nested = diagnostic("noise(tag: 'ab\ncd')");
        assert_eq!((nested.1, nested.2, nested.3), (1, 12, 11));
        let later = diagnostic("search synth\nnoise(tag: \"ab");
        assert_eq!((later.1, later.2, later.3), (2, 12, 24));
    }

    #[test]
    fn string_literal_lexing_2x_triple_quotes_keep_multiline_content_raw() {
        assert_eq!(value_of("\"\"\"\"\"\""), "");
        assert_eq!(value_of("\"\"\"hi\"\"\""), "hi");
        // LF and CRLF inside the delimiters are content, never terminators.
        assert_eq!(value_of("\"\"\"a\nb\"\"\""), "a\nb");
        assert_eq!(
            value_of("\"\"\"line1\r\nline2\nline3\"\"\""),
            "line1\r\nline2\nline3"
        );
        // A run shorter than three quotes is content, and escapes are not
        // processed in this form.
        assert_eq!(value_of("\"\"\"say \"hi\" now\"\"\""), "say \"hi\" now");
        assert_eq!(value_of("\"\"\"a\"\"b\"\"\""), "a\"\"b");
        assert_eq!(value_of("\"\"\"\\n\\t\"\"\""), "\\n\\t");
        // The literal is one token, and the next token starts on the line where
        // the closing run ended.
        let tokens = lex("\"\"\"a\nb\"\"\"\nnoise()");
        assert_eq!(tokens[0].kind, TokenKind::String);
        assert_eq!((tokens[0].line, tokens[0].column), (1, 1));
        assert_eq!((tokens[1].lexeme.as_str(), tokens[1].line), ("noise", 3));
    }

    #[test]
    fn string_literal_lexing_2x_unterminated_triple_quotes_are_l002_at_the_opener() {
        // Any text or line break without the closing run is one `L002`, however
        // much of the delimiter is present.
        for source in [
            "\"\"\"",
            "\"\"\"ab",
            "\"\"\"a\nb",
            "\"\"\"a\"",
            "\"\"\"a\nb\"\"",
            "\"\"\"\"",
        ] {
            let (message, line, column, index) = diagnostic(source);
            assert_eq!(message, "L002: Unterminated string", "source {source:?}");
            assert_eq!((line, column, index), (1, 1, 0), "source {source:?}");
        }
        // In a call the opener is the reported column, and the failure is a
        // clean diagnostic rather than a panic or a retry.
        let nested = diagnostic("noise(tag: \"\"\"open\n");
        assert_eq!(nested.0, "L002: Unterminated string");
        assert_eq!((nested.1, nested.2, nested.3), (1, 12, 11));
    }

    #[test]
    fn string_literal_lexing_2x_lexeme_is_the_source_spelling_of_every_form() {
        // The parser compares non-string tokens by lexeme, so the token shape
        // has to stay uniform: a `String` lexeme is always its source text,
        // delimiters included, and its value is always the decoded content.
        for (source, lexeme, value) in [
            (r#""a\nb""#, r#""a\nb""#, "a\nb"),
            ("'a\\tb'", "'a\\tb'", "a\tb"),
            ("\"\"\"a\nb\"\"\"", "\"\"\"a\nb\"\"\"", "a\nb"),
            ("\"\"\"hi\"\"\"", "\"\"\"hi\"\"\"", "hi"),
        ] {
            let tokens = lex(source);
            assert_eq!(tokens[0].kind, TokenKind::String, "source {source:?}");
            assert_eq!(tokens[0].lexeme, lexeme, "source {source:?}");
            assert_eq!(tokens[0].string_value.as_deref(), Some(value), "{source:?}");
            // The lexeme covers exactly the literal in the source.
            assert_eq!(tokens[1].index, source.len(), "source {source:?}");
        }
    }
}

/// Boolean literals, the `null`/`none` identifiers and the strict lowercase
/// rule of the 2.x reserved words.
///
/// Upstream's lexer compares an identifier run against its keyword table with
/// exact case (`lang/lexer.js`), so `true`/`false` are the only spellings that
/// become `Boolean` literals: `True`, `FALSE`, `true1` and `false_` are plain
/// identifiers. `null` and `none` are not in the table at all, so they stay
/// identifiers in every spelling, and no case folding happens anywhere.
#[cfg(test)]
mod keyword_bool_null_2x_tests {
    use super::{Token, TokenKind, tokenize_dsl};
    use crate::dsl::{DslValue, parse_dsl};

    fn tokens(source: &str) -> Vec<Token> {
        tokenize_dsl(source, "<test>").expect("source tokenizes")
    }

    /// Every token except the EOF sentinel, as (kind, lexeme).
    fn parts(source: &str) -> Vec<(TokenKind, String)> {
        tokens(source)
            .into_iter()
            .filter(|token| token.kind != TokenKind::Eof)
            .map(|token| (token.kind, token.lexeme))
            .collect()
    }

    fn kinds(source: &str) -> Vec<TokenKind> {
        parts(source).into_iter().map(|(kind, _)| kind).collect()
    }

    /// The values of the named arguments of the first call of `body`, in order.
    fn argument_values(body: &str) -> Vec<DslValue> {
        let source = format!("search synth\n{body}\nrender(o0)\n");
        let parsed =
            parse_dsl(&source, "keywords.dsl").unwrap_or_else(|error| panic!("{body}: {error}"));
        let chain = parsed.chains.into_iter().next().expect("one chain");
        let call = match chain.calls.into_iter().next().expect("one call") {
            crate::dsl::DslChainElement::Call(call) => call,
            other => panic!("expected a call, got {other:?}"),
        };
        call.args
            .into_iter()
            .filter(|argument| argument.name.is_some())
            .map(|argument| argument.value)
            .collect()
    }

    #[test]
    fn keyword_bool_null_2x_lowercase_booleans_are_keyword_tokens() {
        assert_eq!(
            parts("true"),
            vec![(TokenKind::Keyword, "true".to_string())]
        );
        assert_eq!(
            parts("false"),
            vec![(TokenKind::Keyword, "false".to_string())]
        );
        // Positional and named use keeps the kind, so the parser can find them.
        assert_eq!(
            kinds("noise(a: true, false)"),
            vec![
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Identifier,
                TokenKind::Punctuation,
                TokenKind::Keyword,
                TokenKind::Punctuation,
                TokenKind::Keyword,
                TokenKind::Punctuation,
            ]
        );
    }

    #[test]
    fn keyword_bool_null_2x_cased_and_glued_booleans_are_identifiers() {
        // No case folding and no prefix matching: one whole identifier each.
        for word in ["True", "FALSE", "TRUE", "False", "true1", "false_", "truE"] {
            assert_eq!(
                parts(word),
                vec![(TokenKind::Identifier, word.to_string())],
                "{word}"
            );
        }
        // Side by side the boundary is visible in one token list.
        assert_eq!(
            parts("true True true1"),
            vec![
                (TokenKind::Keyword, "true".to_string()),
                (TokenKind::Identifier, "True".to_string()),
                (TokenKind::Identifier, "true1".to_string()),
            ]
        );
    }

    #[test]
    fn keyword_bool_null_2x_booleans_parse_into_boolean_literals() {
        assert_eq!(
            argument_values("noise(a: true, b: false)"),
            vec![DslValue::Bool(true), DslValue::Bool(false)]
        );
        // A cased spelling is an identifier with that exact name, never a bool.
        for (word, name) in [("True", "True"), ("FALSE", "FALSE"), ("true1", "true1")] {
            let values = argument_values(&format!("noise(a: {word})"));
            assert_eq!(values.len(), 1, "{word}");
            match &values[0] {
                DslValue::Identifier { name: parsed, .. } => assert_eq!(parsed, name, "{word}"),
                other => panic!("{word} parsed as {other:?}, not an identifier"),
            }
        }
    }

    #[test]
    fn keyword_bool_null_2x_null_and_none_are_identifiers() {
        // `null` and `none` are outside the keyword table in every spelling.
        for word in ["null", "none", "NULL", "None", "nullx", "none0", "nulL"] {
            assert_eq!(
                parts(word),
                vec![(TokenKind::Identifier, word.to_string())],
                "{word}"
            );
        }
        assert_eq!(
            kinds("null none NULL None nullx none0"),
            vec![TokenKind::Identifier; 6]
        );
        // In call arguments they parse as identifiers, not as literals.
        for word in ["null", "none", "NULL", "None"] {
            let values = argument_values(&format!("noise(a: {word})"));
            assert_eq!(values.len(), 1, "{word}");
            match &values[0] {
                DslValue::Identifier { name, .. } => assert_eq!(name, word, "{word}"),
                other => panic!("{word} parsed as {other:?}, not an identifier"),
            }
        }
    }

    #[test]
    fn keyword_bool_null_2x_reserved_words_are_strictly_lowercase() {
        // The four structural words stay keywords only in their own spelling.
        for word in ["search", "let", "render", "subchain"] {
            assert_eq!(
                parts(word),
                vec![(TokenKind::Keyword, word.to_string())],
                "{word}"
            );
        }
        // Uppercase and prefixed/suffixed forms are whole identifiers.
        for word in [
            "SEARCH",
            "RENDER",
            "LET",
            "SUBCHAIN",
            "Search",
            "let_x",
            "search2",
            "render_out",
            "subchain_a",
            "lets",
        ] {
            assert_eq!(
                parts(word),
                vec![(TokenKind::Identifier, word.to_string())],
                "{word}"
            );
        }
        assert_eq!(
            parts("let let_x LET search2 SEARCH"),
            vec![
                (TokenKind::Keyword, "let".to_string()),
                (TokenKind::Identifier, "let_x".to_string()),
                (TokenKind::Identifier, "LET".to_string()),
                (TokenKind::Identifier, "search2".to_string()),
                (TokenKind::Identifier, "SEARCH".to_string()),
            ]
        );
    }
}

/// Numeric literal boundaries against the canonical noisemaker 2.x lexer
/// (`noisemaker-2.x shaders/src/lang/lexer.js`). The dot belongs to a literal
/// only when a digit follows it, and there is no exponent, hex or underscore
/// grammar: those spellings split into a number and the following token.
#[cfg(test)]
mod numeric_literal_boundaries_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    // Kind, lexeme, numeric value (when any), line and column for every token,
    // so the split of a literal is asserted exactly and nothing is ignored.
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

    #[test]
    fn numeric_literal_boundaries_2x_plain_and_leading_zero_spellings() {
        // Integers, decimals and leading zeros are one NUMBER whose value is
        // the parsed f64; the lexeme keeps the spelling and there is no octal
        // or hex reading.
        for (source, lexeme, value) in [
            ("0", "0", 0.0),
            ("42", "42", 42.0),
            ("00", "00", 0.0),
            ("007", "007", 7.0),
            ("3.25", "3.25", 3.25),
        ] {
            assert_eq!(
                scanned(source),
                vec![
                    (TokenKind::Number, lexeme.to_string(), Some(value), 1, 1),
                    (TokenKind::Eof, String::new(), None, 1, lexeme.len() + 1),
                ],
                "{source}"
            );
        }
    }

    #[test]
    fn numeric_literal_boundaries_2x_leading_dot_is_one_number() {
        // A leading dot with a digit after it opens the literal, so `.5` is a
        // single NUMBER, not a dot and a number.
        assert_eq!(
            scanned(".5"),
            vec![
                (TokenKind::Number, ".5".to_string(), Some(0.5), 1, 1),
                (TokenKind::Eof, String::new(), None, 1, 3),
            ]
        );
        assert_eq!(
            scanned(".75"),
            vec![
                (TokenKind::Number, ".75".to_string(), Some(0.75), 1, 1),
                (TokenKind::Eof, String::new(), None, 1, 4),
            ]
        );
    }

    #[test]
    fn numeric_literal_boundaries_2x_trailing_dot_never_joins_the_number() {
        // The dot is only a fraction when a digit follows it, so `12.` is the
        // NUMBER 12 and then the DOT, at end of input and before `)`.
        assert_eq!(
            scanned("12."),
            vec![
                (TokenKind::Number, "12".to_string(), Some(12.0), 1, 1),
                (TokenKind::Punctuation, ".".to_string(), None, 1, 3),
                (TokenKind::Eof, String::new(), None, 1, 4),
            ]
        );
        assert_eq!(
            scanned("12.)"),
            vec![
                (TokenKind::Number, "12".to_string(), Some(12.0), 1, 1),
                (TokenKind::Punctuation, ".".to_string(), None, 1, 3),
                (TokenKind::Punctuation, ")".to_string(), None, 1, 4),
                (TokenKind::Eof, String::new(), None, 1, 5),
            ]
        );
        // A zero integer part behaves the same way.
        assert_eq!(
            scanned("0."),
            vec![
                (TokenKind::Number, "0".to_string(), Some(0.0), 1, 1),
                (TokenKind::Punctuation, ".".to_string(), None, 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 3),
            ]
        );
    }

    #[test]
    fn numeric_literal_boundaries_2x_multi_dot_splits_into_two_numbers() {
        // `1.2.3` is NUMBER 1.2 then NUMBER .3: the second dot opens a fresh
        // literal, so no truncated number and no NaN.
        assert_eq!(
            scanned("1.2.3"),
            vec![
                (TokenKind::Number, "1.2".to_string(), Some(1.2), 1, 1),
                (TokenKind::Number, ".3".to_string(), Some(0.3), 1, 4),
                (TokenKind::Eof, String::new(), None, 1, 6),
            ]
        );
        // Only the last dot is stranded when no digit follows it.
        assert_eq!(
            scanned("1.2.3."),
            vec![
                (TokenKind::Number, "1.2".to_string(), Some(1.2), 1, 1),
                (TokenKind::Number, ".3".to_string(), Some(0.3), 1, 4),
                (TokenKind::Punctuation, ".".to_string(), None, 1, 6),
                (TokenKind::Eof, String::new(), None, 1, 7),
            ]
        );
    }

    #[test]
    fn numeric_literal_boundaries_2x_no_exponent_hex_or_underscore_grammar() {
        // An exponent letter is an identifier start, not part of the number.
        assert_eq!(
            scanned("1e5"),
            vec![
                (TokenKind::Number, "1".to_string(), Some(1.0), 1, 1),
                (TokenKind::Identifier, "e5".to_string(), None, 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 4),
            ]
        );
        // A signed exponent keeps the sign as its own operator token.
        assert_eq!(
            scanned("1E-3"),
            vec![
                (TokenKind::Number, "1".to_string(), Some(1.0), 1, 1),
                (TokenKind::Identifier, "E".to_string(), None, 1, 2),
                (TokenKind::Operator, "-".to_string(), None, 1, 3),
                (TokenKind::Number, "3".to_string(), Some(3.0), 1, 4),
                (TokenKind::Eof, String::new(), None, 1, 5),
            ]
        );
        // Hex has no grammar either: `0x10` is NUMBER 0 then IDENT x10.
        assert_eq!(
            scanned("0x10"),
            vec![
                (TokenKind::Number, "0".to_string(), Some(0.0), 1, 1),
                (TokenKind::Identifier, "x10".to_string(), None, 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 5),
            ]
        );
        // A digit separator is an identifier start, so the number stops first.
        assert_eq!(
            scanned("1_000"),
            vec![
                (TokenKind::Number, "1".to_string(), Some(1.0), 1, 1),
                (TokenKind::Identifier, "_000".to_string(), None, 1, 2),
                (TokenKind::Eof, String::new(), None, 1, 6),
            ]
        );
    }

    #[test]
    fn numeric_literal_boundaries_2x_call_argument_context() {
        // In real call arguments `.5` stays one NUMBER and `12.` is NUMBER 12
        // plus DOT, which is what the parser sees for a chain-able argument.
        assert_eq!(
            scanned("noise(scale: .5, octaves: 12.)"),
            vec![
                (TokenKind::Identifier, "noise".to_string(), None, 1, 1),
                (TokenKind::Punctuation, "(".to_string(), None, 1, 6),
                (TokenKind::Identifier, "scale".to_string(), None, 1, 7),
                (TokenKind::Punctuation, ":".to_string(), None, 1, 12),
                (TokenKind::Number, ".5".to_string(), Some(0.5), 1, 14),
                (TokenKind::Punctuation, ",".to_string(), None, 1, 16),
                (TokenKind::Identifier, "octaves".to_string(), None, 1, 18),
                (TokenKind::Punctuation, ":".to_string(), None, 1, 25),
                (TokenKind::Number, "12".to_string(), Some(12.0), 1, 27),
                (TokenKind::Punctuation, ".".to_string(), None, 1, 29),
                (TokenKind::Punctuation, ")".to_string(), None, 1, 30),
                (TokenKind::Eof, String::new(), None, 1, 31),
            ]
        );
        // A trailing dot inside a nested call argument splits the same way, and
        // the columns after it are unchanged.
        assert_eq!(
            scanned("noise(seed: 1.2.3)"),
            vec![
                (TokenKind::Identifier, "noise".to_string(), None, 1, 1),
                (TokenKind::Punctuation, "(".to_string(), None, 1, 6),
                (TokenKind::Identifier, "seed".to_string(), None, 1, 7),
                (TokenKind::Punctuation, ":".to_string(), None, 1, 11),
                (TokenKind::Number, "1.2".to_string(), Some(1.2), 1, 13),
                (TokenKind::Number, ".3".to_string(), Some(0.3), 1, 16),
                (TokenKind::Punctuation, ")".to_string(), None, 1, 18),
                (TokenKind::Eof, String::new(), None, 1, 19),
            ]
        );
    }
}

/// Parity checks for the 2.x string forms against the canonical
/// `shaders/src/lang/lexer.js` contract: single- and double-quoted literals
/// decode the `\n`, `\t`, `\r`, `\\`, `\"` and `\'` escapes, the
/// `"""..."""` form keeps its content raw across line breaks while line and
/// column keep advancing, and an open literal is one `L002` reported at the
/// quote that opened it.
#[cfg(test)]
mod string_literals_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    fn tokens_of(source: &str) -> Vec<super::Token> {
        tokenize_dsl(source, "<test>").expect("source tokenizes")
    }

    fn value_of(source: &str) -> String {
        let tokens = tokens_of(source);
        assert_eq!(tokens[0].kind, TokenKind::String, "source {source:?}");
        tokens[0].string_value.clone().expect("a string value")
    }

    #[test]
    fn string_literals_2x_escapes_decode_in_both_quote_styles() {
        for (source, expected) in [
            (r#""a\nb""#, "a\nb"),
            (r#""a\tb""#, "a\tb"),
            (r#""a\rb""#, "a\rb"),
            (r#""a\\b""#, "a\\b"),
            (r#""a\"b""#, "a\"b"),
            (r#""a\'b""#, "a'b"),
            (r#"'a\nb'"#, "a\nb"),
            (r#"'a\tb'"#, "a\tb"),
            (r#"'a\rb'"#, "a\rb"),
            (r#"'a\\b'"#, "a\\b"),
            (r#"'a\"b'"#, "a\"b"),
            (r#"'a\'b'"#, "a'b"),
            (r#""\n\t\r\\\"\'""#, "\n\t\r\\\"'"),
            (r#"'\n\t\r\\\"\''"#, "\n\t\r\\\"'"),
        ] {
            assert_eq!(value_of(source), expected, "source {source:?}");
        }
        // The lexeme stays the source spelling, delimiters and escapes
        // included, so a diagnostic can quote the literal as written.
        for source in [r#""a\nb""#, r#"'a\tb'"#] {
            let tokens = tokens_of(source);
            assert_eq!(tokens[0].lexeme, source, "source {source:?}");
            assert_eq!(tokens[1].kind, TokenKind::Eof, "source {source:?}");
            assert_eq!(tokens[1].index, source.len(), "source {source:?}");
        }
        // An escaped delimiter never closes the literal, and the token after
        // it starts on the same line past the closing quote.
        let quoted = tokens_of(r#"'a\'b' z"#);
        assert_eq!(quoted[0].string_value.as_deref(), Some("a'b"));
        assert_eq!(
            (quoted[1].lexeme.as_str(), quoted[1].line, quoted[1].column),
            ("z", 1, 8)
        );
        let doubled = tokens_of(r#""a\"b" z"#);
        assert_eq!(doubled[0].string_value.as_deref(), Some("a\"b"));
        assert_eq!((doubled[1].lexeme.as_str(), doubled[1].column), ("z", 8));
    }

    #[test]
    fn string_literals_2x_triple_quoted_content_is_raw_and_spans_lines() {
        // Nothing is decoded inside `"""..."""`, and a raw line break is
        // content rather than a terminator.
        assert_eq!(value_of("\"\"\"\"\"\""), "");
        assert_eq!(value_of("\"\"\"hi\"\"\""), "hi");
        assert_eq!(value_of("\"\"\"l1\nl2\nl3\"\"\""), "l1\nl2\nl3");
        assert_eq!(value_of("\"\"\"a\r\nb\"\"\""), "a\r\nb");
        // Escapes stay literal in this form: backslash sequences are content.
        assert_eq!(value_of("\"\"\"\\n\\t\\r\\\\\"\"\""), "\\n\\t\\r\\\\");
        assert_eq!(value_of("\"\"\"a\\\"b\"\"\""), "a\\\"b");
        // A shorter quote run inside is content.
        assert_eq!(value_of("\"\"\"a \"b\" c\"\"\""), "a \"b\" c");

        // Line and column follow the literal: the closing run ends on line 3,
        // so `z` is on line 3 and the end of input one column later, with the
        // byte index counted from the real source length.
        let tokens = tokens_of("\"\"\"l1\nl2\nl3\"\"\" z");
        assert_eq!(tokens[0].kind, TokenKind::String);
        assert_eq!(
            (tokens[0].line, tokens[0].column, tokens[0].index),
            (1, 1, 0)
        );
        assert_eq!(tokens[0].lexeme, "\"\"\"l1\nl2\nl3\"\"\"");
        assert_eq!(
            (tokens[1].lexeme.as_str(), tokens[1].line, tokens[1].column),
            ("z", 3, 7)
        );
        assert_eq!((tokens[1].index, tokens[2].index), (15, 16));
        assert_eq!(tokens[1].index, "\"\"\"l1\nl2\nl3\"\"\" ".len());

        // A CRLF pair advances one line, so `z` lands on line 2 column 6.
        let crlf = tokens_of("\"\"\"a\r\nb\"\"\" z");
        assert_eq!(crlf[0].string_value.as_deref(), Some("a\r\nb"));
        assert_eq!(
            (crlf[1].lexeme.as_str(), crlf[1].line, crlf[1].column),
            ("z", 2, 6)
        );
        assert_eq!((crlf[1].index, crlf[2].index), (11, 12));

        // Midnight through a call: the token after a multi-line literal keeps
        // its own line, column and byte index.
        let call = tokens_of("noise(tag: \"\"\"a\nb\"\"\").write(o0)");
        let literal = &call[4];
        assert_eq!(
            (literal.kind, literal.line, literal.column, literal.index),
            (TokenKind::String, 1, 12, 11)
        );
        assert_eq!(literal.string_value.as_deref(), Some("a\nb"));
        assert_eq!(
            (
                call[5].lexeme.as_str(),
                call[5].line,
                call[5].column,
                call[5].index
            ),
            (")", 2, 5, 20)
        );
        assert_eq!(
            (
                call[9].lexeme.as_str(),
                call[9].kind,
                call[9].line,
                call[9].column
            ),
            ("o0", TokenKind::Surface, 2, 13)
        );
    }

    #[test]
    fn string_literals_2x_unterminated_reports_l002_at_the_opening_quote() {
        for (source, line, column) in [
            ("s\nt\n  'open", 3, 3),
            ("s\nt\n  \"ab", 3, 3),
            ("s\nt\n  \"ab\ncd\"", 3, 3),
            ("s\nt\n  'ab\ncd'", 3, 3),
            ("s\nt\n  \"ab\\", 3, 3),
            ("s\n  \"\"\"open\nmore", 2, 3),
            ("s\n  \"\"\"a\nb\"\"", 2, 3),
            ("\"\"\"one\ntwo\nthree", 1, 1),
        ] {
            let error = tokenize_dsl(source, "<test>").expect_err("the literal is open");
            assert_eq!(
                error.message, "L002: Unterminated string",
                "source {source:?}"
            );
            assert_eq!(
                (error.line, error.column),
                (line, column),
                "source {source:?}: {error}"
            );
            assert_eq!(error.source_name, "<test>", "source {source:?}");
        }
        // The index points at the opening quote byte, not the end of input.
        let error = tokenize_dsl("s\nt\n  'open", "<test>").expect_err("the literal is open");
        assert_eq!(error.index, 6);
        assert_eq!("s\nt\n  'open".as_bytes()[error.index], b'\'');
        // The same source through the parser fails with the same location and
        // no panic.
        let parsed =
            super::super::parse_dsl("s\nt\n  \"\"\"open\nmore", "<test>").expect_err("open");
        assert_eq!(
            (parsed.message.as_str(), parsed.line, parsed.column),
            ("L002: Unterminated string", 3, 3)
        );
    }
}

/// Canonical noisemaker 2.x lexer parity for an inline `/*...*/` block comment
/// used as a token separator (`shaders/src/lang/lexer.js`): the comment is
/// trivia, so it ends the token before it and starts the token after it.
#[cfg(test)]
mod block_comment_separation_2x_tests {
    use super::{TokenKind, tokenize_dsl};

    fn tokens(source: &str) -> Vec<(TokenKind, String, usize, usize)> {
        tokenize_dsl(source, "<test>")
            .expect("source tokenizes")
            .into_iter()
            .map(|token| (token.kind, token.lexeme, token.line, token.column))
            .collect()
    }

    #[test]
    fn block_comment_separation_2x_splits_identifiers_numbers_and_output_refs() {
        // `a/*c*/b` keeps two identifiers; the second starts after the comment.
        assert_eq!(
            tokens("a/*c*/b"),
            vec![
                (TokenKind::Identifier, "a".to_string(), 1, 1),
                (TokenKind::Identifier, "b".to_string(), 1, 7),
                (TokenKind::Eof, String::new(), 1, 8),
            ]
        );
        // `1/*c*/2` must not fuse into one number.
        assert_eq!(
            tokens("1/*c*/2"),
            vec![
                (TokenKind::Number, "1".to_string(), 1, 1),
                (TokenKind::Number, "2".to_string(), 1, 7),
                (TokenKind::Eof, String::new(), 1, 8),
            ]
        );
        // `o0/*c*/.write` is surface reference, dot and member, with the dot
        // not glued onto `o0`.
        assert_eq!(
            tokens("o0/*c*/.write"),
            vec![
                (TokenKind::Surface, "o0".to_string(), 1, 1),
                (TokenKind::Punctuation, ".".to_string(), 1, 8),
                (TokenKind::Identifier, "write".to_string(), 1, 9),
                (TokenKind::Eof, String::new(), 1, 14),
            ]
        );
    }

    #[test]
    fn block_comment_separation_2x_does_not_nest() {
        // The comment closes at the first `*/`, so ` c` is code and `c` lands
        // at column 14; no second `*/` is left over.
        assert_eq!(
            tokens("/* a /* b */ c"),
            vec![
                (TokenKind::Identifier, "c".to_string(), 1, 14),
                (TokenKind::Eof, String::new(), 1, 15),
            ]
        );
    }

    #[test]
    fn block_comment_separation_2x_multiline_advances_line_and_column() {
        // The body spans one line break, so `b` is on line 2 and restarts its
        // column count from the last newline.
        assert_eq!(
            tokens("a /* line1\nline2 */ b"),
            vec![
                (TokenKind::Identifier, "a".to_string(), 1, 1),
                (TokenKind::Identifier, "b".to_string(), 2, 10),
                (TokenKind::Eof, String::new(), 2, 11),
            ]
        );
    }

    #[test]
    fn block_comment_separation_2x_unterminated_is_l003_at_the_opener() {
        let error = tokenize_dsl("/* unterminated", "<test>").expect_err("comment is open");
        assert_eq!(error.message, "L003: Unterminated block comment");
        assert_eq!((error.line, error.column, error.index), (1, 1, 0));
        // An opener after code anchors at the `/*`, not at the end of input.
        let error = tokenize_dsl("a/* unterminated", "<test>").expect_err("comment is open");
        assert_eq!(error.message, "L003: Unterminated block comment");
        assert_eq!((error.line, error.column, error.index), (1, 2, 1));
    }
}
