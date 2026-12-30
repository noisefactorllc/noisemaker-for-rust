import hashlib
from pathlib import Path
import unittest

from scripts.transpiler.preprocess import (
    _SHARED_DIR,
    _expand_includes,
    _load_shared_include,
    compute_include_digest,
    compute_shader_digest,
    normalize,
)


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

    def test_every_line_ending_form_expands_like_lf(self):
        """A CR-only or CRLF source must expand to the LF expansion modulo line
        ending flavour, with and without a trailing newline after the directive.
        Before the lone-CR normalisation an unterminated CR-only entry handed an
        LF-free line to the validator, so the directive was rejected outright."""
        eol_sets = (("\n",), ("\r\n",), ("\r",), ("\r\n", "\r"), ("\r", "\r\n"))
        for eols in eol_sets:
            for trailing in (False, True):
                for dep in ("X", "X\n", ""):
                    entry = eols[0].join(("before", '#include "shared/h.glsl"', "after"))
                    entry += eols[0] if trailing else ""
                    lf_entry = entry.replace("\r\n", "\n").replace("\r", "\n")
                    with self.subTest(eol=eols, trailing=trailing, dep=dep):
                        got = _expand_includes(entry, {"shared/h.glsl": dep})
                        want = _expand_includes(lf_entry, {"shared/h.glsl": dep})
                        self.assertEqual(got.replace("\r\n", "\n").replace("\r", "\n"), want)
                        self.assertNotIn("#include", got)

    def test_include_directive_at_eof_terminates_the_output_line(self):
        """An included file whose text has no trailing newline must not fuse the
        last dependency line with the following entry line."""
        for trailing in (False, True):
            entry = '#include "shared/h.glsl"' + ("\n" if trailing else "")
            with self.subTest(trailing=trailing):
                out = _expand_includes(entry, {"shared/h.glsl": "uint f() { return 1u; }"})
                self.assertEqual(out, "uint f() { return 1u; }" + ("\n" if trailing else ""))
        fused = '#include "shared/h.glsl"\nafter\n'
        self.assertEqual(_expand_includes(fused, {"shared/h.glsl": "dep;"}), "dep;\nafter\n")

    def test_commented_out_include_never_enters_dependency_graph(self):
        """Dependencies inside comments must be masked, so they neither expand
        nor get recorded in the digest dependency map."""
        includes = {
            "shared/outer.glsl": '/* #include "shared/inner.glsl" */\nint a;\n// #include "shared/also.glsl"\n',
            "shared/inner.glsl": "int inner;\n",
        }
        entry = '#include "shared/outer.glsl"\nvoid main() { int b = a; }\n'
        out = _expand_includes(entry, includes)
        self.assertIn("int a;", out)
        self.assertNotIn("int inner;", out)
        digest = compute_shader_digest(entry, includes=includes)
        self.assertEqual(
            digest,
            compute_include_digest(
                "glsl/main.glsl", entry, {"shared/outer.glsl": includes["shared/outer.glsl"]}
            ),
        )

    def test_include_graph_rejects_diamonds_and_long_cycles(self):
        """Re-inclusion via a second path is a duplicate (not silently skipped),
        and a three-hop cycle reports the whole chain."""
        diamond = {
            "shared/a.glsl": '#include "shared/d.glsl"\n',
            "shared/c.glsl": '#include "shared/d.glsl"\n',
            "shared/d.glsl": "int d;\n",
        }
        with self.assertRaises(ValueError) as ctx:
            _expand_includes('#include "shared/a.glsl"\n#include "shared/c.glsl"\n', diamond)
        self.assertIn("duplicate-include: shared/d.glsl", str(ctx.exception))

        cycle = {
            "shared/a.glsl": '#include "shared/b.glsl"\n',
            "shared/b.glsl": '#include "shared/c.glsl"\n',
            "shared/c.glsl": '#include "shared/a.glsl"\n',
        }
        with self.assertRaises(ValueError) as ctx:
            _expand_includes('#include "shared/a.glsl"\n', cycle)
        self.assertIn("shared/a.glsl -> shared/b.glsl -> shared/c.glsl -> shared/a.glsl",
                      str(ctx.exception))

    def test_include_name_grammar_and_resolver_contract(self):
        """Only `shared/<flat-name>.glsl` is addressable, and both the dict and
        callable resolver forms fail closed on a missing target."""
        for bad in (
            '#include "/shared/hash.glsl"',
            '#include "shared/nested/x.glsl"',
            '#include "shared/a\\\\b.glsl"',
            '/* note */ #include "shared/hash.glsl"',
            '#include "shared/"',
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                _expand_includes(bad + "\n", {"shared/hash.glsl": "int h;\n"})

        self.assertEqual(
            _expand_includes('   \t#include "shared/h.glsl"\n', {"shared/h.glsl": "X"}),
            "X\n",
        )

        requested = []

        def resolver(name):
            requested.append(name)
            return "int d;\n" if name == "shared/d.glsl" else None

        self.assertEqual(_expand_includes('#include "shared/d.glsl"\n', resolver), "int d;\n")
        self.assertEqual(requested, ["shared/d.glsl"])
        with self.assertRaises(FileNotFoundError):
            _expand_includes('#include "shared/none.glsl"\n', resolver)
        with self.assertRaises(FileNotFoundError):
            _expand_includes('#include "shared/none.glsl"\n', object())

    def test_shared_root_loader_rejects_traversal_without_touching_disk(self):
        """`_load_shared_include` is the last line of defence: no name can escape
        the shared directory, and nothing outside it is ever read."""
        for bad in (
            "shared/../metadata.json",
            "shared/./hash.glsl",
            "shared/sub/../../hash.glsl",
            "shared/a\\\\b.glsl",
            "shared/",
            "",
            "base/hash.glsl",
        ):
            with self.subTest(bad=bad):
                self.assertIsNone(_load_shared_include(bad))
        self.assertTrue(_SHARED_DIR.is_absolute(), _SHARED_DIR)
        text = _load_shared_include("shared/hash.glsl")
        self.assertIsInstance(text, str)
        self.assertNotIn("#version", text)

    def test_bom_prefixed_include_fails_closed(self):
        """A UTF-8 BOM is not whitespace to str.strip()/`\\s`, so a BOM glued to
        `#include` used to slip past directive detection: the raw directive line
        was emitted verbatim and the dependency silently vanished from the
        canonical digest. The include line must instead be validated on its raw
        text and rejected (the BOM itself stays legal on a non-include line, as
        invalidated at the top of a source it simply survives)."""
        bom = "\ufeff"
        # Whitespace and BOMs mixed in either order, so a guard that strips only
        # one of the two (e.g. `masked.lstrip(bom).strip()`) still detects it.
        prefixes = (bom, "  " + bom, "\t" + bom, bom + "  ", " " + bom + "\t ", bom + bom)
        for eol in ("\n", "\r\n", "\r"):
            for prefix in prefixes:
                entry = prefix + '#include "shared/hash.glsl"' + eol + "void main() {}" + eol
                with self.subTest(eol=eol, prefix=prefix), self.assertRaises(ValueError):
                    _expand_includes(entry, {"shared/hash.glsl": "int h;\n"})
                with self.subTest(eol=eol, prefix=prefix), self.assertRaises(ValueError):
                    compute_shader_digest(entry, includes={"shared/hash.glsl": "int h;\n"})
                with self.subTest(eol=eol, prefix=prefix), self.assertRaises(ValueError):
                    normalize(entry, includes={"shared/hash.glsl": "int h;\n"})
        # Without a BOM the same source still expands normally, prefixed or not.
        for prefix in ("", "  ", "\t "):
            entry = prefix + '#include "shared/hash.glsl"\nvoid main() {}\n'
            with self.subTest(prefix=prefix):
                self.assertEqual(
                    _expand_includes(entry, {"shared/hash.glsl": "int h;\n"}),
                    "int h;\nvoid main() {}\n",
                )
        # A BOM on an ordinary line is not an include and must still round-trip.
        for prefix in (bom, "  " + bom):
            with self.subTest(prefix=prefix):
                self.assertEqual(_expand_includes(prefix + "#version 300 es\n", {}),
                                 prefix + "#version 300 es\n")

    def test_bom_cannot_mask_version_ban_in_dependency(self):
        """The dependency `#version` ban must see through a UTF-8 BOM.

        `\\ufeff` is not whitespace to `str.isspace()`/`\\s`, so a BOM glued to
        `#version` inside an include used to be accepted and inlined verbatim —
        a dependency could then re-declare the stage version. The ban is
        validated on the raw dependency text, so the BOM must be skipped there
        exactly as it is skipped when detecting a directive."""
        bom = "\ufeff"
        for eol in ("\n", "\r\n"):
            for version_line in (
                bom + "#version 300 es",
                "  " + bom + "#version 300 es",
                bom + "  #   version 300 es",
                " " + bom + "\t " + "#  version 300 es",
                bom + bom + "#version 300 es",
                "#version 300 es",
            ):
                dep = version_line + eol + "int x;" + eol
                entry = '#include "shared/v.glsl"' + eol
                with self.subTest(eol=eol, line=version_line), self.assertRaises(ValueError) as ctx:
                    _expand_includes(entry, {"shared/v.glsl": dep})
                self.assertIn("must not contain a #version directive", str(ctx.exception))
                with self.subTest(eol=eol, line=version_line), self.assertRaises(ValueError):
                    compute_shader_digest(entry, includes={"shared/v.glsl": dep})
        # The ban is about `#version`, not about the BOM: a BOM'd body that has
        # no version directive still expands, and its BOM is preserved.
        self.assertEqual(
            _expand_includes('#include "shared/h.glsl"\nA\n', {"shared/h.glsl": bom + "int h;\n"}),
            bom + "int h;\nA\n",
        )

    def test_bom_only_dependency_is_not_fused_or_digest_collapsed(self):
        """A dependency whose whole text is a lone BOM must still terminate the
        expanded line, and must not digest like an empty dependency."""
        bom = "\ufeff"
        self.assertEqual(
            _expand_includes('#include "shared/h.glsl"\nA\n', {"shared/h.glsl": bom}),
            bom + "\nA\n",
        )
        src = '#include "shared/h.glsl"\n'
        self.assertEqual(len(compute_shader_digest(src, includes={"shared/h.glsl": bom})), 64)
        self.assertNotEqual(
            compute_shader_digest(src, includes={"shared/h.glsl": bom}),
            compute_shader_digest(src, includes={"shared/h.glsl": ""}),
        )

    def test_canonical_digest_is_ordered_and_field_framed(self):
        """Dependency order must not matter, while stage path, dependency name
        and dependency text must each change the digest; empty dependencies are
        still recorded."""
        src = '#include "shared/a.glsl"\n#include "shared/b.glsl"\n'
        deps = {"shared/a.glsl": "int a;\n", "shared/b.glsl": "int b;\n"}
        reordered = {"shared/b.glsl": "int b;\n", "shared/a.glsl": "int a;\n"}
        base = compute_shader_digest(src, includes=deps)
        self.assertEqual(base, compute_shader_digest(src, includes=reordered))
        self.assertNotEqual(base, compute_shader_digest(src, includes=deps, stage_path="glsl/x.glsl"))
        self.assertNotEqual(
            base,
            compute_shader_digest(src, includes={"shared/a.glsl": "int a;\n", "shared/b.glsl": "int B;\n"}),
        )
        empty = compute_shader_digest('void main() {}\n#include "shared/a.glsl"\n',
                                      includes={"shared/a.glsl": ""})
        self.assertEqual(len(empty), 64)
        self.assertNotEqual(
            empty,
            compute_shader_digest("void main() {}\n", includes={"shared/a.glsl": ""}),
        )
        self.assertEqual(len(base), 64)
        self.assertTrue(all(c in "0123456789abcdef" for c in base))

    def test_include_digest_frames_utf8_bytes(self):
        """Length framing is over UTF-8 bytes, so a non-ASCII dependency and its
        ASCII twin cannot collide on character count."""
        ascii_dep = {"shared/a.glsl": "// hello world\n"}
        utf8_dep = {"shared/a.glsl": "// h\u00e9llo w\u00f6rld\n"}
        src = '#include "shared/a.glsl"\n'
        self.assertNotEqual(
            compute_include_digest("glsl/main.glsl", src, ascii_dep),
            compute_include_digest("glsl/main.glsl", src, utf8_dep),
        )
        self.assertEqual(
            compute_include_digest("glsl/main.glsl", src, utf8_dep),
            compute_shader_digest(src, includes=utf8_dep),
        )


if __name__ == "__main__":
    unittest.main()
