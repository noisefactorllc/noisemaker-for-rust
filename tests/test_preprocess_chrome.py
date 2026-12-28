"""Regression: filter/chrome horizontal + vertical blur reciprocal.

The chBlurH / chBlurV passes both funnel the smoothness slider through
``smoothness / 100.0``. Relaxed-math backends lower that division to an
approximate reciprocal multiply, so the canonical source must be adapted to an
explicit f32-reciprocal multiply for both orientations.
"""

import unittest

from scripts.transpiler.preprocess import _adapt_canonical_source

_EXPECTED = "float(smoothness) * float(1.0 / 100.0)"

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


class TestChromeBlurReciprocal(unittest.TestCase):
    def test_both_orientations_adapt_the_smoothness_division(self):
        for program, source in (("chBlurH", _H), ("chBlurV", _V)):
            with self.subTest(program=program):
                adapted = _adapt_canonical_source(source, "filter/chrome")
                self.assertIn(
                    "float radius = mix(1.0, 16.0, %s);" % _EXPECTED,
                    adapted,
                )
                self.assertNotIn("smoothness / 100.0", adapted)

    def test_orientation_source_is_preserved_apart_from_the_reciprocal(self):
        for program, source in (("chBlurH", _H), ("chBlurV", _V)):
            with self.subTest(program=program):
                adapted = _adapt_canonical_source(source, "filter/chrome")
                self.assertEqual(adapted, source.replace("smoothness / 100.0", _EXPECTED))
                self.assertEqual(len(adapted.splitlines()), len(source.splitlines()))


if __name__ == "__main__":
    unittest.main()
