import json
import re
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent.parent
KIT_DIR = ROOT / "export-kit"
CONFIG_PATH = KIT_DIR / "kit.config.json"
README_TEMPLATE = KIT_DIR / "kit" / "README.template.md"

# Namespace -> effect count, as published in docs/EFFECTS.md.
EXPECTED_NAMESPACE_COUNTS = {
    "classicNoisedeck": 8,
    "filter": 116,
    "filter3d": 2,
    "mixer": 17,
    "points": 11,
    "render": 12,
    "synth": 29,
    "synth3d": 8,
}
PLACEHOLDER = re.compile(r"\{\{([A-Za-z0-9_]+)\}\}")
DOCUMENTED_RUN = re.compile(r"\brun (\S+) --width (\d+) --height (\d+)")


def relpath_problem(value):
    """Return why `value` is not a safe kit-relative path, or None if it is."""

    if not isinstance(value, str):
        return "not a string"
    if not value:
        return "empty path"
    if "\\" in value:
        return "backslash separator"
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in value):
        return "control character"
    if value.startswith("/"):
        return "absolute path"
    if value.endswith("/"):
        return "trailing separator"
    if re.match(r"\A[A-Za-z]:", value):
        return "drive-qualified path"
    segments = value.split("/")
    if any(segment in ("", ".", "..") for segment in segments):
        return "empty, current, or parent segment"
    return None


def export_source_path(destination, subtrees):
    """Map a kit path back to its repository path via the declared subtrees."""

    for subtree in subtrees:
        root = subtree["to"].rstrip("/")
        if destination == root:
            return subtree["from"].rstrip("/")
        prefix = root + "/"
        if destination.startswith(prefix):
            return subtree["from"].rstrip("/") + "/" + destination[len(prefix) :]
    return None


def missing_required_files(root, subtrees, require_files):
    """Kit paths in `require_files` with no repository file behind them."""

    missing = []
    for destination in require_files:
        source = export_source_path(destination, subtrees)
        if source is None or not (Path(root) / source).is_file():
            missing.append(destination)
    return missing


def load_json(path):
    with open(path, "r", encoding="utf-8") as handle:
        return json.load(handle)


def load_config():
    return load_json(CONFIG_PATH)


class ExportKitTest(unittest.TestCase):
    def test_export_kit_config_is_valid_and_matches_catalog(self):
        self.assertTrue(CONFIG_PATH.is_file(), "missing export-kit/kit.config.json")
        config = load_config()

        self.assertEqual(config.get("configVersion"), 1)
        self.assertEqual(config.get("id"), "rust")
        self.assertEqual(config.get("series"), "2.0")
        self.assertEqual(config.get("compat", {}).get("mode"), "list")

        metadata_rel = config.get("compat", {}).get("fromBundleMetadata")
        self.assertIsNotNone(metadata_rel, "compat.fromBundleMetadata missing")
        self.assertIsNone(relpath_problem(metadata_rel), "unsafe fromBundleMetadata")

        metadata_path = ROOT / metadata_rel
        self.assertTrue(metadata_path.is_file(), f"missing {metadata_rel}")

        metadata = load_json(metadata_path)
        effects = metadata.get("effects", {})
        self.assertIsInstance(effects, dict, "catalog effects must be a map")
        self.assertEqual(len(effects), 203, "expected 203 catalog effects")

        counts = {}
        for effect_id, effect in effects.items():
            namespace, _, name = effect_id.partition("/")
            self.assertTrue(name, f"effect id {effect_id} lacks a '/name' part")
            self.assertEqual(effect.get("id"), effect_id, f"{effect_id} id mismatch")
            self.assertEqual(
                effect.get("namespace"), namespace, f"{effect_id} namespace mismatch"
            )
            self.assertTrue(
                effect.get("func"), f"effect {effect_id} should declare a non-empty func"
            )
            self.assertTrue(
                effect.get("domain"),
                f"effect {effect_id} should declare a non-empty domain",
            )
            self.assertIsInstance(effect.get("tags"), list, f"{effect_id} tags")
            self.assertIsInstance(effect.get("params"), dict, f"{effect_id} params")
            self.assertIsInstance(effect.get("passes"), list, f"{effect_id} passes")
            self.assertTrue(effect.get("passes"), f"{effect_id} declares no passes")
            self.assertEqual(
                set(effect.get("paramNames", ())),
                set(effect.get("params", {})),
                f"{effect_id} paramNames drift from params",
            )
            counts[namespace] = counts.get(namespace, 0) + 1

            for param_name, spec in effect.get("params", {}).items():
                self.assertIsInstance(spec, dict, f"{effect_id}.{param_name} spec")
                self.assertTrue(
                    spec.get("type"), f"{effect_id}.{param_name} lacks a type"
                )
            for position, stage in enumerate(effect.get("passes", ())):
                label = f"{effect_id} pass #{position}"
                self.assertIsInstance(stage, dict, label)
                self.assertTrue(stage.get("name"), f"{label} lacks a name")
                self.assertTrue(stage.get("program"), f"{label} lacks a program")
                self.assertIsInstance(stage.get("outputs"), dict, f"{label} outputs")
                key = stage.get("key")
                if key is not None:
                    # Skipped stages in point/volume pipelines carry a null key.
                    self.assertEqual(
                        key, f"{effect_id}:{stage['program']}", f"{label} key"
                    )

        for effect_id in [
            "points/heightGrid",
            "render/meshRender",
            "render/renderLandscape3d",
            "synth/roll",
            "synth3d/heightmap3d",
        ]:
            self.assertIn(effect_id, effects, f"expected {effect_id} in catalog")

        self.assertEqual(counts, EXPECTED_NAMESPACE_COUNTS)


class ExportKitLayoutTest(unittest.TestCase):
    def setUp(self):
        self.config = load_config()
        self.subtrees = self.config["subtrees"]
        self.require_files = self.config["requireFiles"]

    def test_subtrees_are_safe_distinct_prefixes_of_existing_sources(self):
        self.assertIsInstance(self.subtrees, list)
        self.assertTrue(self.subtrees, "subtrees must not be empty")

        destinations = []
        for subtree in self.subtrees:
            for key in ("from", "to"):
                value = subtree.get(key)
                self.assertIsNone(
                    relpath_problem(value), f"unsafe subtree {key}: {value!r}"
                )
            self.assertIsNone(
                relpath_problem(subtree["from"]), f"unsafe from {subtree['from']!r}"
            )
            source = ROOT / subtree["from"]
            self.assertTrue(source.exists(), f"missing subtree source {subtree['from']}")
            destinations.append(subtree["to"].rstrip("/"))

        self.assertEqual(
            len(destinations), len(set(destinations)), "duplicate subtree destinations"
        )
        ordered = sorted(destinations)
        for earlier, later in zip(ordered, ordered[1:]):
            self.assertFalse(
                later.startswith(earlier + "/"),
                f"nested subtree destinations {earlier} and {later}",
            )

    def test_required_files_all_exist_behind_a_declared_subtree(self):
        self.assertIsInstance(self.require_files, list)
        self.assertTrue(self.require_files, "requireFiles must not be empty")
        self.assertEqual(
            len(self.require_files),
            len(set(self.require_files)),
            "duplicate requireFiles entries",
        )
        for destination in self.require_files:
            self.assertIsNone(
                relpath_problem(destination), f"unsafe requireFiles: {destination!r}"
            )

        self.assertEqual(
            missing_required_files(ROOT, self.subtrees, self.require_files),
            [],
            "requireFiles entries are missing or outside every subtree",
        )

    def test_licenses_copy_existing_files_to_safe_destinations(self):
        licenses = self.config.get("licenses", [])
        self.assertTrue(licenses, "licenses must not be empty")
        for entry in licenses:
            self.assertTrue(
                (ROOT / entry["from"]).is_file(), f"missing license {entry['from']}"
            )
            self.assertIsNone(
                relpath_problem(entry["to"]), f"unsafe license target {entry['to']!r}"
            )
            self.assertTrue(
                entry["to"].startswith("LICENSES/"),
                f"license {entry['to']} should live under LICENSES/",
            )

    def test_compat_metadata_ships_inside_a_declared_subtree(self):
        metadata_rel = self.config["compat"]["fromBundleMetadata"]
        self.assertTrue(
            any(
                metadata_rel == subtree["from"]
                or metadata_rel.startswith(subtree["from"].rstrip("/") + "/")
                for subtree in self.subtrees
            ),
            f"{metadata_rel} is outside every exported subtree",
        )

    def test_inject_target_is_a_bare_filename_and_matches_the_documented_command(self):
        inject = self.config.get("inject", {})
        target = inject.get("target")
        self.assertIsNone(relpath_problem(target), f"unsafe inject.target: {target!r}")
        self.assertNotIn("/", target, "inject.target must be a bare file name")
        self.assertEqual(inject.get("type"), "dsl-file")
        self.assertFalse(self.config.get("pageTemplate"), "pageTemplate must be false")

        template = README_TEMPLATE.read_text(encoding="utf-8")
        runs = DOCUMENTED_RUN.findall(template)
        self.assertTrue(runs, "README template documents no run command")
        for program, width, height in runs:
            self.assertEqual(program, target, f"documented program {program}")
            self.assertGreaterEqual(int(width), 1)
            self.assertGreaterEqual(int(height), 1)

    def test_readme_template_commands_point_at_exported_paths(self):
        template = README_TEMPLATE.read_text(encoding="utf-8")
        self.assertIsNone(relpath_problem("engine/Cargo.toml"))

        manifests = set(re.findall(r"--manifest-path (\S+)", template))
        self.assertTrue(manifests, "README template documents no --manifest-path")
        for manifest in manifests:
            self.assertIsNone(relpath_problem(manifest), f"unsafe {manifest!r}")
            self.assertIsNotNone(
                export_source_path(manifest, self.subtrees),
                f"{manifest} is not produced by any subtree",
            )
            self.assertTrue(
                (ROOT / export_source_path(manifest, self.subtrees)).is_file(),
                f"{manifest} maps to a missing manifest",
            )

    def test_readme_template_placeholders_are_known(self):
        template = README_TEMPLATE.read_text(encoding="utf-8")
        self.assertEqual(
            set(PLACEHOLDER.findall(template)),
            {"NM_PROGRAM_NAME", "NM_ENGINE_VERSION", "NM_EFFECT_LIST"},
            "unexpected or missing README placeholders",
        )
        self.assertTrue(
            template.startswith("# {{NM_PROGRAM_NAME}}"),
            "README template must start with the program name heading",
        )

    def test_forbid_dirs_are_bare_names_and_cover_the_shader_tree(self):
        forbid = self.config.get("forbidDirs", [])
        self.assertTrue(forbid, "forbidDirs must not be empty")
        for name in forbid:
            self.assertIsInstance(name, str)
            self.assertTrue(name, "empty forbidDirs entry")
            self.assertNotIn("/", name, f"forbidDirs entry {name!r} is not a bare name")
            self.assertNotIn(name, (".", ".."), f"unsafe forbidDirs entry {name!r}")
        self.assertIn("shaders", forbid, "shaders must never ship in the kit")
        self.assertTrue((ROOT / "shaders").is_dir(), "expected a shaders directory")

    def test_engine_bytes_prefixes_are_declared_subtrees(self):
        prefixes = self.config.get("engineBytesFrom", [])
        self.assertTrue(prefixes, "engineBytesFrom must not be empty")
        destinations = [subtree["to"].rstrip("/") for subtree in self.subtrees]
        for prefix in prefixes:
            self.assertIsInstance(prefix, str)
            if not prefix.endswith("/"):
                self.fail(f"engineBytesFrom entry {prefix!r} needs a trailing slash")
            bare = prefix.rstrip("/")
            self.assertIsNone(relpath_problem(bare), f"unsafe prefix {prefix!r}")
            self.assertTrue(
                any(dest == bare or dest.startswith(bare + "/") for dest in destinations),
                f"{prefix} is not an exported subtree root",
            )


class ExportKitNegativeControlTest(unittest.TestCase):
    """Prove the validation helpers above actually reject bad kit input."""

    def test_relpath_guard_rejects_escaping_and_ambiguous_paths(self):
        rejected = [
            "",
            "/etc/passwd",
            "../outside.dsl",
            "engine/../../outside.dsl",
            "engine/./lib.rs",
            "engine//lib.rs",
            "engine/src/",
            "engine\\src\\lib.rs",
            "C:/windows/system32.dsl",
            "program\x00.dsl",
            "program\n.dsl",
            None,
            42,
        ]
        for value in rejected:
            with self.subTest(value=value):
                self.assertIsNotNone(
                    relpath_problem(value), f"{value!r} should be rejected"
                )

        for value in [
            "program.dsl",
            "engine/src/lib.rs",
            "LICENSES/noisemaker-for-rust-LICENSE.txt",
            "engine/Cargo.lock",
        ]:
            with self.subTest(value=value):
                self.assertIsNone(relpath_problem(value), f"{value!r} is safe")

    def test_export_source_path_needs_a_segment_boundary(self):
        subtrees = load_config()["subtrees"]
        self.assertEqual(export_source_path("engine/src/lib.rs", subtrees), "src/lib.rs")
        self.assertEqual(export_source_path("engine/Cargo.toml", subtrees), "Cargo.toml")
        for destination in [
            "program.dsl",
            "engine",
            "enginex/Cargo.toml",
            "engine/",
            "engineer/src/lib.rs",
        ]:
            with self.subTest(destination=destination):
                self.assertIsNone(
                    export_source_path(destination, subtrees),
                    f"{destination!r} should not map to a subtree",
                )

    def test_missing_required_file_is_reported_against_a_partial_export(self):
        subtrees = [{"from": "Cargo.toml", "to": "engine/Cargo.toml"}]
        require_files = ["engine/Cargo.toml", "engine/src/lib.rs"]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Cargo.toml").write_text("[package]\n", encoding="utf-8")
            self.assertEqual(
                missing_required_files(root, subtrees, require_files),
                ["engine/src/lib.rs"],
            )
            (root / "src").mkdir()
            (root / "src" / "lib.rs").write_text("", encoding="utf-8")
            subtrees.append({"from": "src", "to": "engine/src"})
            self.assertEqual(missing_required_files(root, subtrees, require_files), [])
            (root / "src" / "lib.rs").unlink()
            self.assertEqual(
                missing_required_files(root, subtrees, require_files),
                ["engine/src/lib.rs"],
            )


if __name__ == "__main__":
    unittest.main()
