import unittest

from scripts.transpiler.preprocess import normalize


class TestPreprocessIncludes(unittest.TestCase):
    def test_expands_hash_include_and_fails_closed(self):
        builtin_src = (
            '#version 300 es\n'
            '#include "shared/hash.glsl"\n'
            '#include "shared/hash.glsl"\n'
            'void main() { uint x = nm_hash_u32(42u); }\n'
        )
        builtin_res = normalize(builtin_src)
        self.assertEqual(builtin_res["source"].count("uint nm_hash_u32(uint u)"), 1)
        self.assertIn("uvec3 nm_pcg3d(uvec3 v)", builtin_res["source"])
        self.assertNotIn("#include", builtin_res["source"])

        includes = {
            "shared/hash.glsl": "uint nm_pcg(uint v) { return v * 747796405u + 2891336453u; }\n",
            "shared/a.glsl": '#include "shared/b.glsl"\n',
            "shared/b.glsl": '#include "shared/a.glsl"\n',
        }
        src = '#version 300 es\n#include "shared/hash.glsl"\nvoid main() { uint x = nm_pcg(1u); }\n'
        result = normalize(src, includes=includes)
        self.assertIn("uint nm_pcg(uint v)", result["source"])
        self.assertNotIn("#include", result["source"])

        with self.assertRaises(FileNotFoundError):
            normalize('#include "shared/missing.glsl"\nvoid main() {}\n', includes=includes)

        with self.assertRaises(ValueError):
            normalize('#include "shared/a.glsl"\nvoid main() {}\n', includes=includes)

        for bad in (
            '#include "../shared/hash.glsl"\nvoid main() {}\n',
            '#include "other/hash.glsl"\nvoid main() {}\n',
            '#include <shared/hash.glsl>\nvoid main() {}\n',
            '#include "shared/hash.glsl" extra\nvoid main() {}\n',
        ):
            with self.assertRaises(ValueError):
                normalize(bad)


if __name__ == "__main__":
    unittest.main()
