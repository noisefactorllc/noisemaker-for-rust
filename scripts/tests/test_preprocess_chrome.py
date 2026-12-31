"""Regression: filter/chrome horizontal + vertical blur reciprocal.

The chBlurH / chBlurV passes both funnel the smoothness slider through
``smoothness / 100.0``. Relaxed-math backends lower that division to an
approximate reciprocal multiply, so the canonical source must be adapted to an
explicit f32-reciprocal multiply for both orientations.

The adaptation reads the quotient token by token rather than matching one
exact spelling, so reformatted, parenthesized, suffixed, exponent and
line-split spellings of the same quotient are all covered here. chMap has no
smoothness uniform, so nothing matches there and it is returned untouched.
"""

import json
import unittest
from pathlib import Path

from scripts.transpiler.preprocess import _adapt_canonical_source
from scripts.transpiler.typed_ir import emit_typed_ir

_EXPECTED = "float(smoothness) * float(1.0 / 100.0)"
# The rewrite is gated on the blur pass declaring the uniform, which the
# canonical source does; snippets that exercise the quotient carry it too.
# `resolution` and `inputTex` are declared so the emitted-IR test can resolve
# every identifier in the sample shader.
_DECL = (
    "uniform float smoothness;\n"
    "uniform vec2 resolution;\n"
    "uniform sampler2D inputTex;\n"
    "out vec4 fragColor;\n"
)

_H = """void main() {
    vec2 uv = gl_FragCoord.xy / resolution;
    vec2 dirPx = vec2(1.0, 0.0);
    float radius = mix(1.0, 16.0, smoothness / 100.0);
    float sigma = max(radius * 0.5, 0.001);
    fragColor = texture(inputTex, uv);
}
"""

_V = """void main() {
    vec2 uv = gl_FragCoord.xy / resolution;
    vec2 dirPx = vec2(0.0, 1.0);
    float radius = mix(1.0, 16.0, smoothness / 100.0);
    float sigma = max(radius * 0.5, 0.001);
    fragColor = texture(inputTex, uv);
}
"""

_SHADERS = Path(__file__).resolve().parents[2] / "src" / "generated" / "shaders.json"


def _adapt(body):
    """Adapt a snippet and return it without the declaration prefix."""
    adapted = _adapt_canonical_source(_DECL + body, "filter/chrome")
    assert adapted.startswith(_DECL), adapted
    return adapted[len(_DECL):]


def _smoothness_dividends(node, out):
    """Collect every `/` binary whose dividend is the smoothness uniform."""
    if isinstance(node, dict):
        left = node.get("left")
        if (
            node.get("kind") == "binary"
            and node.get("operator") == "/"
            and isinstance(left, dict)
            and left.get("name") == "smoothness"
        ):
            out.append(node)
        for child in node.values():
            _smoothness_dividends(child, out)
    elif isinstance(node, list):
        for child in node:
            _smoothness_dividends(child, out)
    return out


class TestChromeBlurReciprocal(unittest.TestCase):
    def test_both_orientations_adapt_the_smoothness_division(self):
        for program, source in (("chBlurH", _H), ("chBlurV", _V)):
            with self.subTest(program=program):
                adapted = _adapt(source)
                self.assertIn(
                    "float radius = mix(1.0, 16.0, %s);" % _EXPECTED, adapted
                )
                self.assertNotIn("smoothness / 100.0", adapted)

    def test_orientation_source_is_preserved_apart_from_the_reciprocal(self):
        # Nothing else in the shader may change: same lines, same order.
        for program, source in (("chBlurH", _H), ("chBlurV", _V)):
            with self.subTest(program=program):
                self.assertEqual(
                    _adapt(source),
                    source.replace("smoothness / 100.0", _EXPECTED),
                )

    def test_reformatted_quotients_are_adapted(self):
        # Each spelling is a quotient the previous exact-substring guard left
        # standing for the backend to approximate.
        for spelling in (
            "smoothness/100.0",
            "smoothness  /  100.0",
            "smoothness\t/\t100.0",
        ):
            with self.subTest(spelling=spelling):
                self.assertEqual(
                    _adapt("float r = mix(1.0, 16.0, %s);" % spelling),
                    "float r = mix(1.0, 16.0, %s);" % _EXPECTED,
                )

    def test_a_line_split_quotient_keeps_its_line_count(self):
        # Collapsing the newline would reflow an unrelated part of the file.
        body = "float r = smoothness  /\n 100.0;"
        adapted = _adapt(body)
        self.assertEqual(adapted.count("\n"), body.count("\n"))
        self.assertIn(_EXPECTED, adapted)
        self.assertNotIn("smoothness  /", adapted)

    def test_a_line_split_quotient_keeps_crlf(self):
        # A lone CR is read as a line break, but a CRLF pair must stay a pair.
        body = "float r = smoothness  /\r\n 100.0;\r\n"
        adapted = _adapt(body)
        self.assertEqual(adapted.count("\r\n"), body.count("\r\n"))
        self.assertNotIn("\n;", adapted.replace("\r\n", ""))

    def test_adaptation_is_idempotent(self):
        once = _adapt(_H)
        self.assertEqual(_adapt(once), once)
        self.assertNotIn("float(float(smoothness))", once)

    def test_already_cast_dividend_is_left_alone(self):
        for body in (
            "float r = float(smoothness) / 100.0;",
            "float r = float( smoothness ) / 100.0;",
        ):
            with self.subTest(body=body):
                self.assertEqual(_adapt(body), body)

    def test_other_effects_are_untouched(self):
        for effect_id in ("filter/chrome:chMap", "synth/noise", None):
            with self.subTest(effect_id=effect_id):
                source = "float r = smoothness / 100.0;"
                self.assertEqual(_adapt_canonical_source(source, effect_id), source)

    def test_unrelated_divisors_are_untouched(self):
        # chMap declares no smoothness uniform; a dot-member and an unrelated
        # divisor are not this quotient.
        for body in (
            "float r = smoothness / 16.0;",
            "float r = u_smoothness/100.0;",
            "float r = columns / 100.0;",
        ):
            with self.subTest(body=body):
                self.assertEqual(_adapt(body), body)

    def test_other_divisors_are_not_adapted(self):
        # A longer literal only *begins* with 100; it divides by something
        # else, so it is not the reciprocal this correction is about.
        for literal in ("100.5", "100.25", "1000.0", "16.0"):
            with self.subTest(literal=literal):
                body = "float r = smoothness / %s;" % literal
                self.assertEqual(_adapt(body), body)

    def test_every_spelling_of_a_hundred_is_adapted(self):
        # `100.`, `100`, `1e2` and an `f` suffix are the same GLSL value; the
        # previous version left `100.` standing, which is the silent divergence.
        for literal in ("100.0", "100.", "100", "1e2", "100.0f", "100.f"):
            with self.subTest(literal=literal):
                self.assertEqual(
                    _adapt("float r = mix(1.0, 16.0, smoothness / %s);" % literal),
                    "float r = mix(1.0, 16.0, %s);" % _EXPECTED,
                )

    def test_parenthesized_quotients_are_adapted(self):
        # Balanced parens around either operand are the same quotient; both
        # regexes of the previous version required the literal directly after
        # '/', so these shipped the division unadapted and silently.
        for spelling in (
            "smoothness / (100.0)",
            "smoothness / ((100.0))",
            "smoothness / ( 100.0 )",
            "(smoothness) / 100.0",
            "((smoothness)) / 100.0",
            "( smoothness ) / 100.0",
        ):
            with self.subTest(spelling=spelling):
                self.assertEqual(
                    _adapt("float r = mix(1.0, 16.0, %s);" % spelling),
                    "float r = mix(1.0, 16.0, %s);" % _EXPECTED,
                )

    def test_comments_are_not_read_as_code(self):
        # The guard used to run on raw source: a comment holding `smoothness/1e2`
        # aborted generation, and one holding `smoothness / 100.0` was rewritten
        # inside the comment. A comment is not a quotient.
        statement = "float r = smoothness / 100.0;"
        for comment in (
            "// smoothness/1e2 here",
            "// smoothness / 100.0 here",
            "/* smoothness / 100.0 */",
            "/* smoothness/1e2 */",
        ):
            with self.subTest(comment=comment):
                body = comment + "\n" + statement
                adapted = _adapt(body)
                self.assertTrue(adapted.startswith(comment + "\n"), adapted)
                self.assertEqual(
                    adapted,
                    comment + "\n" + "float r = %s;" % _EXPECTED,
                )

    def test_a_compound_divisor_is_not_a_division_by_a_hundred(self):
        body = "float r = smoothness / (columns * 100.0);"
        self.assertEqual(_adapt(body), body)

    def test_a_source_without_the_quotient_is_returned_unchanged(self):
        # chMap shares the effect but never divides smoothness by a hundred;
        # passthrough is the normal outcome, not a build failure.
        for body in ("float s = smoothness;", "float r = smoothness / 16.0;"):
            with self.subTest(body=body):
                self.assertEqual(_adapt(body), body)

    def test_a_qualified_or_multi_declarator_uniform_still_gates_the_rewrite(self):
        # The gate reads a whole `uniform ...;` statement, so `highp float` and
        # `float smoothness, k;` both count. An exact-spelling regex over the
        # declaration missed both and shipped the division unadapted.
        for declaration in (
            "uniform highp float smoothness;\n",
            "uniform mediump float smoothness;\n",
            "uniform float smoothness, k;\n",
            "uniform float k, smoothness;\n",
        ):
            with self.subTest(declaration=declaration.strip()):
                source = declaration + "float r = smoothness / 100.0;\n"
                self.assertEqual(
                    _adapt_canonical_source(source, "filter/chrome"),
                    declaration + "float r = %s;\n" % _EXPECTED,
                )

    def test_a_group_around_the_whole_quotient_keeps_its_parens(self):
        # `2.0 * (smoothness / 100.0)` is a division by a hundred too. The
        # group must survive the rewrite: the opening paren used to be dropped,
        # leaving an unbalanced `)` and a source that no longer parses.
        for body in (
            "float r = 2.0 * (smoothness / 100.0);",
            "float r = (smoothness / 100.0) * 2.0;",
            "float r = (( smoothness / 100.0 ));",
            "float r = 2.0 * ( (smoothness) / 100.0 );",
        ):
            with self.subTest(body=body):
                adapted = _adapt(body)
                self.assertEqual(adapted.count("("), adapted.count(")"), adapted)
                self.assertNotIn("smoothness / 100.0", adapted)
                self.assertIn(_EXPECTED, adapted)

    def test_adapted_sources_are_parenthesis_balanced(self):
        # A rewrite may only swap tokens, never change the nesting depth.
        for body in (
            "float r = smoothness / 100.0;",
            "float r = mix(1.0, 16.0, smoothness / 100.0);",
            "float r = smoothness / (100.0);",
            "float r = (smoothness) / 100.0;",
            "float r = 2.0 * (smoothness / 100.0);",
            "float r = smoothness  /\n 100.0;",
        ):
            with self.subTest(body=body):
                adapted = _adapt(body)
                self.assertEqual(adapted.count("("), adapted.count(")"), adapted)

    def test_an_interleaved_comment_is_refused(self):
        # Masking would read across the comment and drop it, so this is the one
        # case the rewrite cannot handle safely.
        with self.assertRaises(ValueError) as caught:
            _adapt("float r = smoothness /* scale */ / 100.0;")
        self.assertIn("comment inside", str(caught.exception))


class TestChromeGeneratedArtifact(unittest.TestCase):
    def setUp(self):
        self.shaders = json.loads(_SHADERS.read_text())
        self.programs = self.shaders["programs"]
        self.lock = json.loads((_SHADERS.parent / "bundle-lock.json").read_text())

    def test_checked_in_ir_still_carries_the_division(self):
        # Documented pre-rewrite state: this artifact was built before the
        # reciprocal adaptation existed, so it still divides smoothness. The
        # assertion is deliberately narrow — it gates *drift*, so a rebuild
        # that applies the rewrite fails here and the author must flip this
        # test to assert the division is gone. It is not evidence the rewrite
        # ran: `generate_bundle.py --check` validates canonical form and the
        # parameter contract only, and cannot re-derive this IR — the effect
        # sources are not vendored in this repository (generation needs an
        # explicit `--source`).
        for program in ("filter/chrome:chBlurH", "filter/chrome:chBlurV"):
            with self.subTest(program=program):
                found = _smoothness_dividends(self.programs[program]["ir"], [])
                self.assertEqual(len(found), 1)

    def test_checked_in_artifact_matches_the_bundle_lock(self):
        # shaders.json and bundle-lock.json record the same per-program digest;
        # if they ever disagree, the artifact is not the one the lock describes
        # and the staleness above cannot be reasoned about at all.
        for program in ("filter/chrome:chBlurH", "filter/chrome:chBlurV"):
            with self.subTest(program=program):
                self.assertEqual(
                    self.programs[program]["sourceSha256"],
                    self.lock["hashes"][program],
                )

    def test_emitted_ir_no_longer_divides_smoothness(self):
        for program, source in (("chBlurH", _H), ("chBlurV", _V)):
            with self.subTest(program=program):
                ir = emit_typed_ir(_adapt_canonical_source(_DECL + source, "filter/chrome"))
                self.assertEqual(_smoothness_dividends(ir, []), [])
                self.assertIn("construct", json.dumps(ir))


if __name__ == "__main__":
    unittest.main()
