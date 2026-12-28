"""CR-only and CRLF shader sources must preprocess exactly like LF.

Distinct from the DSL lexer, which is LF-only (see test_diagnostic_locations.js
lines 10-11): GLSL/WGSL shader-source preflight reads a bare CR as a line
break, so a `//` comment that ends at CR must not swallow the next line.

Every expectation is derived from the LF input, so a CR/CRLF source can only
pass by matching LF behaviour exactly.
"""

import unittest

from scripts.transpiler.preprocess import (
    _VERSION_DIRECTIVE,
    _expand_includes,
    _normalize_lone_cr,
    _strip_comments,
    _strip_comments_preserving_lines,
    normalize,
)

STAGE = (
    "#version 300 es\n"
    '#include "shared/hash.glsl"\n'
    "#define MAX_PAIRS 32  // trailing note\n"
    "uniform float hardness; // amount\n"
    "in vec2 vUv;\n"
    "out vec4 fragColor;\n"
    "void main() { fragColor = vec4(vUv, hardness, float(nm_hash_u32(MAX_PAIRS))); }\n"
)

INCLUDE = "uint nm_hash_u32(uint u) { return u * 747796405u; } // hash fn\n"

BLOCKY = "// one\nuniform float a;\n/* two\n lines */\nuniform float b; // three\n"

VARIANTS = (("cr", "\r"), ("crlf", "\r\n"))


def _retarget(text, eol):
    return text.replace("\n", eol)


def _lf(text):
    return text.replace("\r\n", "\n").replace("\r", "\n")


def _key(result):
    """Compare results modulo line-ending flavour; code and structure must match."""

    def walk(node):
        if isinstance(node, dict):
            return {k: walk(v) for k, v in sorted(node.items())}
        if isinstance(node, (list, tuple)):
            return [walk(v) for v in node]
        if isinstance(node, str):
            return _lf(node)
        return node

    return walk(result)


class TestPreprocessCrComments(unittest.TestCase):
    def test_normalize_matches_lf_for_cr_and_crlf_sources(self):
        base = normalize(STAGE, includes={"shared/hash.glsl": INCLUDE})
        self.assertEqual(base["outputs"], ["fragColor"])
        self.assertEqual(base["varyings"], ["vUv"])
        self.assertIn("uniform float hardness;", base["source"])
        self.assertIn("747796405", base["source"])
        self.assertNotIn("MAX_PAIRS", base["source"])
        self.assertNotIn("// amount", base["source"])
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                result = normalize(
                    _retarget(STAGE, eol),
                    includes={"shared/hash.glsl": _retarget(INCLUDE, eol)},
                )
                self.assertEqual(_key(result), _key(base))
                self.assertNotIn("trailing note", result["source"])
                self.assertNotIn("// hash fn", result["source"])

    def test_line_comment_ends_at_cr_not_only_lf(self):
        base = _strip_comments("uniform float a; // note\nuniform float b;\n")
        self.assertEqual(base, "uniform float a; \nuniform float b;\n")
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                source = "uniform float a; // note\nuniform float b;\n"
                self.assertEqual(
                    _lf(_strip_comments(_retarget(source, eol))), _lf(base)
                )
        # Raw (un-normalized) CR text: the `//` run must stop at the CR.
        raw = _strip_comments("uniform float a; // note\runiform float b;")
        self.assertNotIn("note", raw)
        self.assertIn("uniform float b;", raw)

    def test_masking_preserves_line_count_for_every_ending(self):
        base = _strip_comments_preserving_lines(BLOCKY)
        self.assertNotIn("three", base)
        self.assertNotIn("one", base)
        self.assertIn("uniform float b;", base)
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                masked = _strip_comments_preserving_lines(
                    _normalize_lone_cr(_retarget(BLOCKY, eol))
                )
                self.assertEqual(
                    [s.rstrip() for s in masked.splitlines()],
                    [s.rstrip() for s in base.splitlines()],
                )
        # Raw CR text: a `//` run still ends at the CR, not at end of input.
        raw_cr = _strip_comments_preserving_lines("// one\runiform float b; // three\r")
        self.assertNotIn("one", raw_cr)
        self.assertNotIn("three", raw_cr)
        self.assertIn("uniform float b;", raw_cr)

    def test_include_directive_after_cr_comment_is_expanded(self):
        source = '// header\n#include "shared/hash.glsl"\nvoid main() {}\n'
        base = _expand_includes(source, {"shared/hash.glsl": INCLUDE})
        self.assertNotIn("#include", base)
        self.assertIn("nm_hash_u32", base)
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                expanded = _expand_includes(
                    _retarget(source, eol),
                    {"shared/hash.glsl": _retarget(INCLUDE, eol)},
                )
                self.assertEqual(_lf(expanded), _lf(base))

    def test_include_still_requires_canonical_directive_with_cr_comment(self):
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                with self.assertRaises(ValueError):
                    _expand_includes(
                        _retarget('#include "shared/hash.glsl" // nope\n', eol),
                        {"shared/hash.glsl": INCLUDE},
                    )

    def test_include_version_directive_is_rejected_for_every_ending(self):
        entry = '#include "shared/hash.glsl"\nvoid main() {}\n'
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                included = "#version 300 es" + eol + "float f() { return 1.0; }" + eol
                with self.assertRaises(ValueError):
                    _expand_includes(
                        _retarget(entry, eol), {"shared/hash.glsl": included}
                    )

    def test_version_directive_detection_agrees_across_endings(self):
        for name, eol in VARIANTS:
            with self.subTest(eol=name):
                masked = _strip_comments_preserving_lines(
                    _retarget("// c\n#version 300 es\n", eol)
                )
                self.assertTrue(_VERSION_DIRECTIVE.search(masked))
                commented = _strip_comments_preserving_lines(
                    _retarget("/* c */ // c\n/* x */\n", eol)
                )
                self.assertFalse(_VERSION_DIRECTIVE.search(commented))


if __name__ == "__main__":
    unittest.main()
