use thiserror::Error;

use super::Location;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{source_name}:{line}:{column}: {message}")]
pub struct DslError {
    pub message: String,
    pub source_name: String,
    pub line: usize,
    pub column: usize,
    pub index: usize,
}

impl DslError {
    pub(crate) fn new(message: impl Into<String>, location: &Location) -> Self {
        Self {
            message: message.into(),
            source_name: location.source_name.clone(),
            line: location.line,
            column: location.column,
            index: location.index,
        }
    }

    /// Render the diagnostic header, the source line it reports, and a caret
    /// under `column`.
    ///
    /// The quoted line keeps its own tab characters and the caret line repeats
    /// exactly the same prefix, so the caret sits under the reported character
    /// at any tab width and nothing is re-aligned to a fixed stop. A `\r` left
    /// by a CRLF ending is dropped, so LF and CRLF sources render the same
    /// snippet. A line past the last non-empty line, or a column past the end
    /// of its line, clamps to the end of the last non-empty line, so the caret
    /// never points at a phantom trailing line or runs past the text.
    pub(crate) fn source_snippet(&self, source: &str) -> String {
        let lines: Vec<&str> = source
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let last = lines.iter().rposition(|line| !line.is_empty()).unwrap_or(0);
        let (target, width) = match self.line.checked_sub(1) {
            // The reported line exists, so it is the one quoted and the one
            // the caret prefix is cut from.
            Some(index) if index <= last => (
                lines[index],
                self.column
                    .saturating_sub(1)
                    .min(lines[index].chars().count()),
            ),
            // A location with no line, or past the last non-empty line, points
            // at the end of the text.
            _ => (lines[last], lines[last].chars().count()),
        };
        let prefix: String = target.chars().take(width).collect();
        format!("{self}\n{target}\n{prefix}^")
    }
}

#[cfg(test)]
mod tests {
    use super::DslError;
    use crate::dsl::compile_dsl;

    /// Simulate a display that renders a tab as `tab_stop` columns wide.
    fn expand(text: &str, tab_stop: usize) -> String {
        let mut out = String::new();
        let mut column = 0;
        for character in text.chars() {
            if character == '\t' {
                let width = tab_stop - column % tab_stop;
                out.extend(std::iter::repeat_n(' ', width));
                column += width;
            } else {
                out.push(character);
                column += 1;
            }
        }
        out
    }

    /// The quoted line and the index of the caret cell as a display of the
    /// given tab width renders them.
    fn rendered(snippet: &str, tab_stop: usize) -> (String, usize) {
        let mut lines = snippet.lines();
        let header = lines.next().expect("snippet starts with the header");
        assert!(
            header.contains(": "),
            "header carries the message: {snippet:?}"
        );
        let source = lines.next().expect("snippet quotes the source line");
        let caret = lines.next().expect("snippet places a caret");
        assert!(lines.next().is_none(), "snippet has three lines");
        assert!(caret.ends_with('^'), "caret line ends with ^: {caret:?}");
        assert!(!snippet.contains('\r'), "CR stays out: {snippet:?}");
        let column = expand(caret, tab_stop).chars().count() - 1;
        (expand(source, tab_stop), column)
    }

    /// The quoted line must be reproduced byte for byte from `expected`, and the
    /// display cell named by the 1-based `column` must hold `target` at every
    /// tab width; the header must keep that same 1-based column.
    fn assert_caret_under(snippet: &str, expected: &str, column: usize, target: char) {
        assert_eq!(snippet.lines().nth(1), Some(expected), "{snippet:?}");
        for tab_stop in [1, 2, 4, 8] {
            let (rendered_line, caret) = rendered(snippet, tab_stop);
            assert_eq!(
                rendered_line.chars().nth(caret),
                Some(target),
                "tab width {tab_stop}: {snippet:?}"
            );
        }
        assert!(
            snippet
                .lines()
                .next()
                .unwrap()
                .contains(&format!(":{column}:")),
            "{snippet:?}"
        );
    }

    fn error_at(line: usize, column: usize) -> DslError {
        DslError {
            message: "P001: synthetic".into(),
            source_name: "tab.dsl".into(),
            line,
            column,
            index: 0,
        }
    }

    #[test]
    fn error_formatter_tab_caret_aligns_under_tabbed_lf_line() {
        let source = "search synth\n\t\tnotReal().write(o0)\n";
        let error = compile_dsl(source, "tab.dsl").expect_err("unknown effect");
        assert_eq!((error.line, error.column), (2, 3), "{error}");
        let snippet = error.source_snippet(source);
        // Two tabs stay quoted verbatim; `notReal` follows them, so column 3
        // is its first letter.
        assert_caret_under(&snippet, "\t\tnotReal().write(o0)", 3, 'n');
    }

    #[test]
    fn error_formatter_tab_caret_aligns_under_tabbed_crlf_line() {
        let lf = "search synth\n\t\tnotReal().write(o0)\n";
        let crlf = "search synth\r\n\t\tnotReal().write(o0)\r\n";
        let error = compile_dsl(crlf, "tab.dsl").expect_err("unknown effect");
        assert_eq!((error.line, error.column), (2, 3), "{error}");
        let snippet = error.source_snippet(crlf);
        assert_caret_under(&snippet, "\t\tnotReal().write(o0)", 3, 'n');
        // The CRLF source renders the identical snippet as the LF one.
        assert_eq!(
            snippet,
            compile_dsl(lf, "tab.dsl")
                .expect_err("unknown effect")
                .source_snippet(lf)
        );
    }

    #[test]
    fn error_formatter_tab_caret_aligns_after_an_inline_tab() {
        let source = "search synth\n\tseed\tnoise()\n";
        let error = compile_dsl(source, "tab.dsl").expect_err("seed needs a number");
        assert_eq!((error.line, error.column), (2, 7), "{error}");
        let snippet = error.source_snippet(source);
        // The caret follows the second tab, not the line start.
        assert_caret_under(&snippet, "\tseed\tnoise()", 7, 'n');
    }

    #[test]
    fn error_formatter_tab_caret_aligns_after_a_short_prefix() {
        // Spaces before the tab make the caret land off any tab stop.
        for source in ["search synth\n  \tbad!\n", "search synth\r\n  \tbad!\r\n"] {
            let error = compile_dsl(source, "tab.dsl").expect_err("stray character");
            assert_eq!((error.line, error.column), (2, 7), "{error}");
            let snippet = error.source_snippet(source);
            assert_caret_under(&snippet, "  \tbad!", 7, '!');
        }
    }

    #[test]
    fn error_formatter_tab_caret_quotes_the_reported_line_not_the_last_one() {
        // The diagnostic sits on line 2 of a three-line program; the quoted
        // line must be that one and not the trailing code line.
        for source in [
            "search synth\n\tseed\tnoise()\n\tnoise().write(o0)\n",
            "search synth\r\n\tseed\tnoise()\r\n\tnoise().write(o0)\r\n",
        ] {
            let error = compile_dsl(source, "tab.dsl").expect_err("seed needs a number");
            assert_eq!((error.line, error.column), (2, 7), "{error}");
            let snippet = error.source_snippet(source);
            assert_caret_under(&snippet, "\tseed\tnoise()", 7, 'n');
        }
    }

    #[test]
    fn error_formatter_tab_caret_clamps_end_of_input_to_last_text_line() {
        for source in ["search synth\n\tnoise()\n", "search synth\r\n\tnoise()\r\n"] {
            let error = compile_dsl(source, "tab.dsl").expect_err("S006");
            assert_eq!((error.line, error.column), (2, 2), "{error}");
            let snippet = error.source_snippet(source);
            // Column 2 reuses the leading tab, so the caret's cell is where
            // `noise` starts; the quoted line carries no CR either way.
            assert_caret_under(&snippet, "\tnoise()", 2, 'n');
            // A location on the trailing empty line clamps to the end of the
            // text above it.
            let eof = error_at(4, 1).source_snippet(source);
            assert_eq!(eof.lines().nth(1).unwrap(), "\tnoise()", "{eof:?}");
            let end = expand("\tnoise()", 4).chars().count();
            assert_eq!(rendered(&eof, 4), (expand("\tnoise()", 4), end), "{eof:?}");
        }
    }

    #[test]
    fn error_formatter_tab_caret_clamps_out_of_bounds_location_and_empty_source() {
        let source = "search synth\n\tnoise()";
        // A line beyond the last one, or a saturated one, quotes the last
        // non-empty line and clamps the caret to the end of that text.
        for bad in [error_at(3, 1), error_at(usize::MAX, usize::MAX)] {
            let clamped = bad.source_snippet(source);
            assert_eq!(clamped.lines().nth(1).unwrap(), "\tnoise()", "{clamped:?}");
            let end = expand("\tnoise()", 4).chars().count();
            assert_eq!(
                rendered(&clamped, 4),
                (expand("\tnoise()", 4), end),
                "{clamped:?}"
            );
        }
        // A zero line is not 1-based, so it clamps like an out-of-bounds one.
        let zero = error_at(0, 0).source_snippet(source);
        assert_eq!(zero.lines().nth(1).unwrap(), "\tnoise()", "{zero:?}");
        let end = expand("\tnoise()", 4).chars().count();
        assert_eq!(
            rendered(&zero, 4),
            (expand("\tnoise()", 4), end),
            "{zero:?}"
        );
        // A column past the end of the line clamps to the end of the text.
        let past_end = error_at(99, 40).source_snippet(source);
        assert_eq!(
            rendered(&past_end, 4),
            (expand("\tnoise()", 4), 11),
            "{past_end:?}"
        );
        assert_eq!(
            rendered(&past_end, 2),
            (expand("\tnoise()", 2), 9),
            "{past_end:?}"
        );
        // An empty source still quotes one empty line and never panics.
        let empty = error_at(1, 1).source_snippet("");
        assert_eq!(empty.lines().nth(1), Some(""), "{empty:?}");
        assert_eq!(rendered(&empty, 4), (String::new(), 0), "{empty:?}");
    }
}
