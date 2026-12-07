import unittest

from scripts.transpiler.preprocess import normalize


class TestPreprocessIncludes(unittest.TestCase):
    def test_expands_hash_include_and_fails_closed(self):
        includes = {
            "shared/hash.glsl": "uint nm_pcg(uint v) { return v * 747796405u + 2891336453u; }\n",
            "a.glsl": '#include "b.glsl"\n',
            "b.glsl": '#include "a.glsl"\n',
        }
        src = '#version 300 es\n#include "shared/hash.glsl"\nvoid main() { uint x = nm_pcg(1u); }\n'
        result = normalize(src, includes=includes)
        self.assertIn("uint nm_pcg(uint v)", result["source"])
        self.assertNotIn("#include", result["source"])

        with self.assertRaises(FileNotFoundError):
            normalize('#include "missing.glsl"\nvoid main() {}\n', includes=includes)

        with self.assertRaises(ValueError):
            normalize('#include "a.glsl"\nvoid main() {}\n', includes=includes)


if __name__ == "__main__":
    unittest.main()
