import hashlib
from pathlib import Path
import unittest

from scripts.transpiler.preprocess import _expand_includes, compute_shader_digest, normalize


class TestPreprocessIncludes(unittest.TestCase):
    def test_glsl_includes_require_canonical_directives_and_glsl_names(self):
        sources = {
            "shared/hash.wgsl": "uint hash() { return 1u; }\n",
            "shared/.glsl": "uint hash() { return 1u; }\n",
            "shared/hash.glsl": "uint hash() { return 1u; }\n",
        }
        for directive in (
            '#include "shared/hash.wgsl"',
            '#include "shared/.glsl"',
            '# include "shared/hash.glsl"',
        ):
            with self.subTest(directive=directive), self.assertRaises(ValueError):
                compute_shader_digest(directive, includes=sources)

    def test_include_expansion_preserves_source_line_endings(self):
        for eol in ("\n", "\r\n"):
            source = eol.join(("before", '#include "shared/hash.glsl"', "after", ""))
            for dependency in ("include", f"include{eol}", ""):
                with self.subTest(eol=eol, dependency=dependency):
                    expected = eol.join(("before", dependency.removesuffix(eol), "after", ""))
                    self.assertEqual(
                        _expand_includes(source, {"shared/hash.glsl": dependency}), expected
                    )

    def test_expands_tracked_hash_include_and_fails_closed(self):
        tracked = Path(__file__).resolve().parents[2] / "shaders" / "shared" / "hash.glsl"
        self.assertTrue(tracked.is_file(), f"missing tracked {tracked}")
        tracked_text = tracked.read_text(encoding="utf-8")
        self.assertIn("uint nm_hash_u32(uint u)", tracked_text)
        self.assertNotIn("#version", tracked_text)

        builtin_src = (
            "#version 300 es\n"
            '// #include "shared/missing.glsl"\n'
            '/* #include "shared/also_missing.glsl" */\n'
            '#include "shared/hash.glsl"\n'
            "void main() { uint x = nm_hash_u32(42u); }\n"
        )
        builtin_res = normalize(builtin_src)
        self.assertEqual(builtin_res["source"].count("uint nm_hash_u32(uint u)"), 1)
        self.assertIn("uvec3 nm_pcg3d(uvec3 v)", builtin_res["source"])
        self.assertNotIn("#include", builtin_res["source"])

        dup_src = (
            "#version 300 es\n"
            '#include "shared/hash.glsl"\n'
            '#include "shared/hash.glsl"\n'
            "void main() { uint x = nm_hash_u32(42u); }\n"
        )
        with self.assertRaises(ValueError) as ctx:
            normalize(dup_src)
        self.assertIn("duplicate-include", str(ctx.exception))

        includes = {
            "shared/hash.glsl": "uint nm_pcg(uint v) { return v * 747796405u + 2891336453u; }\n",
            "shared/a.glsl": '#include "shared/b.glsl"\n',
            "shared/b.glsl": '#include "shared/a.glsl"\n',
            "shared/with_version.glsl": "#version 300 es\nuint f(uint v) { return v; }\n",
        }
        src = '#version 300 es\n#include "shared/hash.glsl"\nvoid main() { uint x = nm_pcg(1u); }\n'
        result = normalize(src, includes=includes)
        self.assertIn("uint nm_pcg(uint v)", result["source"])
        self.assertNotIn("#include", result["source"])

        with self.assertRaises(FileNotFoundError):
            normalize('#include "shared/missing.glsl"\nvoid main() {}\n', includes=includes)

        with self.assertRaises(ValueError):
            normalize('#include "shared/a.glsl"\nvoid main() {}\n', includes=includes)

        with self.assertRaises(ValueError):
            normalize('#include "shared/with_version.glsl"\nvoid main() {}\n', includes=includes)

        for bad in (
            '#include "../shared/hash.glsl"\nvoid main() {}\n',
            '#include "other/hash.glsl"\nvoid main() {}\n',
            "#include <shared/hash.glsl>\nvoid main() {}\n",
            '#include "shared/hash.glsl" extra\nvoid main() {}\n',
            '#include "shared/hash.glsl" // trailing comment\nvoid main() {}\n',
            '#include "shared/hash.glsl" /* block comment */\nvoid main() {}\n',
        ):
            with self.assertRaises(ValueError, msg=bad):
                normalize(bad)

        plain = "void main() {}\n"
        self.assertEqual(
            compute_shader_digest(plain),
            hashlib.sha256(plain.strip().encode("utf-8")).hexdigest(),
        )
        d1 = compute_shader_digest(src, includes={"shared/hash.glsl": "uint a() { return 1u; }\n"})
        d2 = compute_shader_digest(src, includes={"shared/hash.glsl": "uint a() { return 2u; }\n"})
        self.assertNotEqual(d1, d2)

        vec_entry = '#include "shared/hash.glsl"\nvoid main(){}\n'
        vec_dep = "uint h(){return 1u;}\n"
        self.assertEqual(
            compute_shader_digest(
                vec_entry,
                includes={"shared/hash.glsl": vec_dep},
                stage_path="glsl/main.glsl",
            ),
            "d70f5102b3651409f6b64e5d6c92c6db88333a75576b16ececebbe3824efb5f0",
        )


if __name__ == "__main__":
    unittest.main()
