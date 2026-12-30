from __future__ import annotations

import contextlib
import io
import json
import os
import subprocess
import unittest
from pathlib import Path, PureWindowsPath
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

from scripts import parity

CONTRACT_REVISION = json.loads(
    (Path(__file__).resolve().parents[1] / "upstream-param-contract.json").read_text(encoding="utf-8")
)["revision"]


class StrictParityTest(unittest.TestCase):
    def test_external_input_harness_uses_file_urls_for_windows_paths(self):
        script = parity._external_input_script(PureWindowsPath("D:/work/noisemaker-for-cpu"))
        self.assertIn("from 'file:///D:/work/noisemaker-for-cpu/src/index.js'", script)
        self.assertNotIn("from 'D:", script)

    def test_external_input_harness_accepts_a_sweep_program_override(self):
        script = parity._external_input_script(PureWindowsPath("D:/work/noisemaker-for-cpu"))
        self.assertIn("const program = programOverride ?? programs[caseId]", script)

    def test_one_byte_difference_fails_without_changing_the_over_two_metric(self):
        metrics = parity._metrics(bytes([60, 105, 165, 255]), bytes([61, 105, 165, 255]))
        self.assertFalse(metrics["pass"])
        self.assertEqual(metrics["max_delta"], 1)
        self.assertEqual(metrics["differing_channels"], 1)
        self.assertEqual(metrics["channels_over_2"], 0)
        record = {"id": "filter/crt", "status": "compared", **metrics}
        report = parity._summarize([record], 1, 0.25, 1)
        with self.assertRaisesRegex(ValueError, "unapproved delta"):
            parity._validate(report, ["filter/crt"])

    def test_identical_bytes_pass_with_zero_tolerance(self):
        metrics = parity._metrics(bytes([60, 105, 165, 255]), bytes([60, 105, 165, 255]))
        report = parity._summarize([{"id": "filter/crt", "status": "compared", **metrics}], 1, 0.25, 1)
        parity._validate(report, ["filter/crt"])
        self.assertEqual(report["byte_exact"], 1)
        self.assertEqual(report["tolerance"], 0)

    def test_default_summary_denominators_are_validated(self):
        metrics = parity._metrics(bytes(4), bytes(4))
        report = parity._summarize([{"id": "filter/crt", "status": "compared", **metrics}], 1, 0.25, 1)
        for key, value in (("expected", 2), ("executed", 0), ("catalog", 5)):
            broken = dict(report)
            broken[key] = value
            with self.assertRaisesRegex(ValueError, "summary denominator mismatch"):
                parity._validate(broken, ["filter/crt"])

    def test_worm_overlay_effects_are_compared_in_ready_mode_not_skipped(self):
        catalog = parity._catalog()
        self.assertEqual(
            parity.OVERLAY_READY_IDS,
            {"filter/fibers", "filter/scratches", "filter/strayHair"},
        )
        for effect_id in sorted(parity.OVERLAY_READY_IDS):
            self.assertIn(effect_id, catalog)
            metrics = parity._metrics(bytes(4), bytes(4))
            record = {
                "id": effect_id,
                "status": "compared",
                "overlay_one_shot": "ready",
                **metrics,
            }
            report = parity._summarize([record], 1, 0.25, 1)
            parity._validate(report, [effect_id])
            self.assertEqual(report["compared"], 1)

    def test_default_summary_states_expected_and_executed_denominators(self):
        metrics = parity._metrics(bytes(4), bytes(4))
        report = parity._summarize([{"id": "filter/crt", "status": "compared", **metrics}], 1, 0.25, 1)
        self.assertEqual(report["expected"], 1)
        self.assertEqual(report["executed"], 1)
        self.assertEqual(report["tolerance"], 0)


class SweepValueTest(unittest.TestCase):
    def test_numeric_parameters_use_bounds_then_step(self):
        self.assertEqual(parity._sweep_value({"type": "float", "default": 0.5, "min": 0, "max": 1}), 1)
        self.assertEqual(parity._sweep_value({"type": "int", "default": 4, "min": -3, "max": 4}), -3)
        self.assertIsNone(parity._sweep_value({"type": "int", "default": 4, "min": 4, "max": 4}))
        self.assertEqual(parity._sweep_value({"type": "float", "default": 1, "step": 0.5}), 1.5)

    def test_cost_scaling_iteration_parameters_capped_at_twice_the_default(self):
        self.assertEqual(
            parity._variant_candidates("synth/mandelbrot", parity._catalog()["synth/mandelbrot"]),
            [("iterations", 1000), ("zoomDepth", 14)],
        )
        candidates = dict(
            parity._variant_candidates("points/buddhabrot", parity._catalog()["points/buddhabrot"])
        )
        self.assertEqual(candidates.get("maxIter"), 400)
        uncapped = dict(parity._variant_candidates("synth/sides", {
            "domain": "image", "kind": "generator", "namespace": "synth", "func": "sides",
            "paramNames": ["sides"],
            "params": {"sides": {"type": "int", "default": 8, "min": 3, "max": 32, "uniform": "sides"}},
        }))
        self.assertEqual(uncapped.get("sides"), 32)
        collapsed = parity._variant_candidates("synth/warp", {
            "domain": "image", "kind": "generator", "namespace": "synth", "func": "warp",
            "paramNames": ["warpIterations"],
            "params": {"warpIterations": {"type": "int", "default": 0, "min": 0, "max": 4, "uniform": "warpIterations"}},
        })
        self.assertEqual(collapsed, [("warpIterations", 1)])

    def test_boolean_color_and_vec3_candidates_differ_from_the_default(self):
        self.assertIs(parity._sweep_value({"type": "boolean", "default": False}), True)
        self.assertEqual(parity._sweep_value({"type": "color", "default": [1, 0, 0]}), [0, 1, 1])
        self.assertEqual(parity._sweep_value({"type": "color", "default": [1, 0, 0, 1]}), [0, 1, 1, 0.5])
        spec = {"type": "vec3", "default": [0.5, 0.5, 1], "min": [-1, -1, -1], "max": [1, 1, 1]}
        self.assertEqual(parity._sweep_value(spec), [1, 0, 0.5])
        per_component = {"type": "vec3", "default": [0, 0, 0], "min": [0, -1, 0], "max": [0.6, 1, 0.4]}
        self.assertEqual(parity._sweep_value(per_component), [0.6, 0, 0.4])

    def test_string_and_member_choices_skip_the_default_and_whitespace(self):
        spec = {
            "type": "string", "default": "Nunito",
            "choices": {"nunito": "Nunito", "serif": "serif", "text": "Hello World"},
        }
        self.assertEqual(parity._sweep_value(spec), "serif")
        member = {"type": "member", "default": "oscType.sine", "choices": {"sine": "oscType.sine", "square": "oscType.square"}}
        self.assertEqual(parity._sweep_value(member), "oscType.square")

    def test_resource_and_compile_time_parameters_have_no_candidate(self):
        self.assertIsNone(parity._sweep_value({"type": "surface", "default": "inputTex"}))
        self.assertIsNone(parity._sweep_value({"type": "palette", "default": 32}))
        self.assertIsNone(parity._sweep_value({"type": "mat3", "default": [1, 0, 0, 0, 1, 0, 0, 0, 1]}))
        self.assertIsNone(parity._sweep_value({"type": "boolean", "default": False, "define": "RIDGES"}))

    def test_variants_are_bounded_and_skip_structural_arguments(self):
        catalog = parity._catalog()
        for effect_id, effect in sorted(catalog.items()):
            candidates = parity._variant_candidates(effect_id, effect)
            self.assertLessEqual(len(candidates), parity.SWEEP_VARIANTS, effect_id)
            base = parity._arguments(effect)
            for name, value in candidates:
                self.assertNotIn(name, base, effect_id)
                self.assertNotEqual(parity._literal(value), parity._literal(effect["params"][name].get("default")), effect_id)
                self.assertFalse(
                    any(character.isspace() for character in parity._literal(value)),
                    f"{effect_id}:{name}",
                )


class SweepPlanTest(unittest.TestCase):
    def _catalog(self):
        return {
            "synth/alpha": {
                "domain": "image", "kind": "generator", "namespace": "synth", "func": "alpha",
                "paramNames": ["alpha", "seed"],
                "params": {
                    "alpha": {"type": "float", "default": 0.5, "min": 0, "max": 1, "uniform": "alpha"},
                    "seed": {"type": "int", "default": 0, "min": 0, "max": 100, "uniform": "seed"},
                },
            },
            "filter/none": {
                "domain": "image", "kind": "filter", "namespace": "filter", "func": "none",
                "paramNames": [], "params": {},
            },
            "points/life": {
                "domain": "image", "kind": "filter", "namespace": "points", "func": "life",
                "iterated": True,
                "paramNames": ["stateSize", "symmetricForces"],
                "params": {
                    "stateSize": {"type": "int", "default": 64, "uniform": "stateSize"},
                    "symmetricForces": {"type": "boolean", "default": False, "uniform": "symmetricForces"},
                },
            },
        }

    def test_plan_has_a_default_case_for_every_effect(self):
        plan = parity._sweep_plan(self._catalog())
        self.assertEqual(sorted(plan), ["filter/none", "points/life", "synth/alpha"])
        for cases in plan.values():
            self.assertEqual(cases[0]["kind"], "default")

    def test_plan_binds_bounded_non_default_variants(self):
        plan = parity._sweep_plan(self._catalog())
        self.assertEqual(
            [case["id"] for case in plan["synth/alpha"]],
            ["synth/alpha", "synth/alpha#param:alpha", "synth/alpha#param:seed"],
        )
        variants = [case for case in plan["synth/alpha"] if case["kind"] == "param"]
        self.assertEqual([(case["param"], case["value"]) for case in variants], [("alpha", 1), ("seed", 100)])

    def test_plan_adds_multi_frame_cases_only_to_stateful_effects(self):
        plan = parity._sweep_plan(self._catalog())
        frames = [case for case in plan["points/life"] if case["kind"] == "frame"]
        self.assertEqual(len(frames), parity.SWEEP_FRAMES)
        self.assertEqual([case["time"] for case in frames], list(parity.SWEEP_TIMES))
        self.assertFalse(any(case["kind"] == "frame" for case in plan["synth/alpha"]))

    def test_all_iterated_catalog_effects_get_frame_cases(self):
        catalog = parity._catalog()
        plan = parity._sweep_plan(catalog)
        for effect_id, effect in catalog.items():
            if effect.get("iterated"):
                self.assertEqual(
                    sum(case["kind"] == "frame" for case in plan[effect_id]),
                    parity.SWEEP_FRAMES, effect_id,
                )
        self.assertEqual(sum(map(len, plan.values())), 678)

    def test_surface_arguments_equal_to_the_default_are_omitted(self):
        catalog = parity._catalog()
        dla = parity._program("points/dla", catalog["points/dla"])
        # Upstream renamed fieldTex to the heightTex canonical parameter and
        # moved the heightTex/diffuseTex defaults to "none", so the parity
        # program binds both explicitly; the omission rule itself stays
        # covered by points/heightGrid below.
        self.assertIn("heightTex:inputTex", dla)
        self.assertIn("diffuseTex:o0", dla)
        grid = parity._program("points/heightGrid", catalog["points/heightGrid"])
        self.assertNotIn("heightTex:", grid)
        self.assertIn("diffuseTex:o0", grid)
        self.assertIn("solid(color:#58c).write(o0); ", grid)
        mixer = parity._program("mixer/blendMode", catalog["mixer/blendMode"])
        self.assertIn("blendTex:inputTex", mixer)

    def test_unknown_parameter_rejection_grows_the_omitted_set(self):
        message = (
            'noisemaker-cpu: <dsl>:1:143: Unknown parameter "diffuseTex" for '
            "points/attractor; accepted: stateSize, attractor, speed, viewMode, "
            "iterationCount"
        )
        omit: set[str] = set()
        self.assertTrue(parity._unknown_parameter_omit(message, omit))
        self.assertEqual(omit, {"diffuseTex"})
        # A rejected name that is already omitted must not loop the retry.
        self.assertFalse(parity._unknown_parameter_omit(message, omit))
        # An accepted parameter name is never omitted.
        accepted = (
            'noisemaker-cpu: <dsl>:1:1: Unknown parameter "speed" for '
            "points/attractor; accepted: stateSize, speed, iterationCount"
        )
        self.assertFalse(parity._unknown_parameter_omit(accepted, set()))

    def test_frame_program_reads_the_prior_output_through_media(self):
        catalog = parity._catalog()
        base = parity._program("points/life", catalog["points/life"])
        feedback = parity._feedback_program(base)
        self.assertIn("media().write(o6)", feedback)
        self.assertIn("read(o0).blendMode(tex:o6,mode:8,mix:50).write(o0)", feedback)
        self.assertTrue(feedback.endswith("render(o0)"))
        external = parity._feedback_program(parity.EXTERNAL_INPUT_PROGRAMS["synth/roll"])
        self.assertIn("search synth,mixer", external)
        self.assertIn("read(o0).blendMode(tex:o6,mode:8,mix:50).write(o0)", external)
        for effect_id, cases in parity._sweep_plan(catalog).items():
            if any(case["kind"] == "frame" for case in cases):
                base = (
                    parity.EXTERNAL_INPUT_PROGRAMS[effect_id]
                    if effect_id in parity.EXTERNAL_INPUT_IDS
                    else parity._program(effect_id, catalog[effect_id])
                )
                self.assertIn("media().write(o6)", parity._feedback_program(base), effect_id)

    def test_full_catalog_plan_ids_are_unique_and_sorted(self):
        plan = parity._sweep_plan(parity._catalog())
        ids = [case["id"] for effect_id in sorted(plan) for case in plan[effect_id]]
        self.assertEqual(ids, sorted(set(ids)))

    def test_sweep_programs_bind_overrides_on_both_cli_paths(self):
        catalog = parity._catalog()
        program = parity._program("synth/gradient", catalog["synth/gradient"], {"color1": [0, 1, 1]})
        self.assertIn("gradient(color1:[0,1,1]", program)
        external = parity._external_program("synth/roll", catalog["synth/roll"], {"gain": 5})
        self.assertIn("roll(gain:5)", external)
        plain = parity._external_program("synth/roll", catalog["synth/roll"], {})
        self.assertIn("roll()", plain)


class SweepValidationTest(unittest.TestCase):
    def _plan(self):
        catalog = {
            "synth/alpha": {
                "domain": "image", "kind": "generator", "namespace": "synth", "func": "alpha",
                "paramNames": ["alpha"],
                "params": {"alpha": {"type": "float", "default": 0.5, "min": 0, "max": 1, "uniform": "alpha"}},
            },
            "points/life": {
                "domain": "image", "kind": "filter", "namespace": "points", "func": "life",
                "paramNames": ["stateSize"],
                "params": {"stateSize": {"type": "int", "default": 64, "uniform": "stateSize"}},
            },
        }
        return parity._sweep_plan(catalog)

    def _results(self, plan):
        results = []
        for effect_id in sorted(plan):
            for case in plan[effect_id]:
                results.append({
                    "id": case["id"], "effect": effect_id,
                    "case": parity._sweep_case_dict(case),
                    "status": "compared", **parity._metrics(bytes(4), bytes(4)),
                })
        return results

    def test_full_plan_validates_with_exact_denominators(self):
        plan = self._plan()
        results = self._results(plan)
        report = parity._summarize_sweep(results, plan, 1, 0.25, 1)
        parity._validate_sweep(report, plan)
        self.assertEqual(report["expected"], len(results))
        self.assertEqual(report["executed"], len(results))
        self.assertEqual(report["byte_exact"], len(results))
        self.assertEqual(report["failed"], 0)
        self.assertEqual(report["tolerance"], 0)
        self.assertEqual(report["sweep"]["variants"], parity.SWEEP_VARIANTS)
        self.assertEqual(report["sweep"]["frames"], parity.SWEEP_FRAMES)
        self.assertEqual(report["sweep"]["times"], list(parity.SWEEP_TIMES))
        self.assertEqual(report["sweep"]["feedback"], "previous-output-surface")

    def test_a_byte_difference_fails_at_tolerance_zero(self):
        plan = self._plan()
        results = self._results(plan)
        results[1]["max_delta"] = 1
        results[1]["differing_channels"] = 1
        results[1]["pass"] = False
        report = parity._summarize_sweep(results, plan, 1, 0.25, 1)
        with self.assertRaisesRegex(ValueError, "unapproved delta"):
            parity._validate_sweep(report, plan)

    def test_an_empty_sweep_fails(self):
        report = parity._summarize_sweep([], {}, 1, 0.25, 1)
        with self.assertRaisesRegex(ValueError, "planned no cases"):
            parity._validate_sweep(report, {})

    def test_a_missing_case_breaks_the_denominator(self):
        plan = self._plan()
        results = self._results(plan)[1:]
        report = parity._summarize_sweep(results, plan, 1, 0.25, 1)
        with self.assertRaisesRegex(ValueError, "sweep denominator"):
            parity._validate_sweep(report, plan)

    def test_an_error_record_counts_as_failed(self):
        plan = self._plan()
        results = self._results(plan)
        results[0].update({"status": "error", "reason": "timeout after 30s"})
        for key in ("max_delta", "mean_delta", "differing_channels", "channels_over_2", "pass"):
            results[0].pop(key)
        report = parity._summarize_sweep(results, plan, 1, 0.25, 1)
        with self.assertRaisesRegex(ValueError, "sweep contains 1 failure"):
            parity._validate_sweep(report, plan)
        self.assertEqual(report["failed"], 1)
        self.assertEqual(report["executed"], len(results) - 1)

    def test_missing_sequence_binary_keeps_every_frame_in_the_denominator(self):
        plan = self._plan()
        frames = [case for case in plan["points/life"] if case["kind"] == "frame"]
        with TemporaryDirectory() as temporary:
            records = parity._compare_frame_sequence(
                SimpleNamespace(size=1, seed=1, timeout=1),
                "points/life", parity._catalog()["points/life"], frames,
                Path(temporary) / "missing-sequence", None, Path(temporary),
            )
        self.assertEqual(len(records), parity.SWEEP_FRAMES)
        self.assertEqual([record["id"] for record in records], [case["id"] for case in frames])
        self.assertTrue(all(record["status"] == "error" for record in records))
        self.assertTrue(all("missing-sequence" in record["reason"] for record in records))

    def test_custom_target_uses_explicit_sequence_binary(self):
        cases = [
            {"kind": "frame", "id": f"filter/feedback#frame:{index}", "time": time}
            for index, time in enumerate(parity.SWEEP_TIMES)
        ]
        args = SimpleNamespace(
            rust=Path("/tmp/other-target/debug/noisemaker-rs"),
            rust_sequence=Path("/tmp/qualified-target/debug/examples/parity_sequence"),
            js=Path("/tmp/oracle/bin/noisemaker-cpu.js"),
            size=1, seed=1, time=0.25, timeout=1, json=None,
        )
        records = [
            {"id": case["id"], "effect": "filter/feedback", "case": parity._sweep_case_dict(case),
             "status": "compared", **parity._metrics(bytes(4), bytes(4)),
             "rust_seconds": 0.01, "js_seconds": 0.01}
            for case in cases
        ]
        with patch.object(parity, "_sweep_plan", return_value={"filter/feedback": cases}), \
             patch.object(parity, "_compare_frame_sequence", return_value=records) as compare, \
             contextlib.redirect_stdout(io.StringIO()):
            result = parity._sweep_main(args, {"filter/feedback": {}}, ["filter/feedback"])
        self.assertEqual(result, 0)
        self.assertEqual(compare.call_args.args[4], args.rust_sequence)

    def test_sweep_with_frames_requires_sequence_binary(self):
        with TemporaryDirectory() as temporary:
            js = _stage_oracle(Path(temporary), CONTRACT_REVISION)
            with patch.object(parity, "_sweep_main", return_value=0) as sweep, \
                 contextlib.redirect_stderr(io.StringIO()) as stderr:
                with self.assertRaises(SystemExit) as failure:
                    parity.main([
                        "--rust", "/tmp/other-target/debug/noisemaker-rs",
                        "--js", str(js),
                        "--only", "filter/feedback", "--sweep",
                    ])
        self.assertEqual(failure.exception.code, 2)
        self.assertIn("--rust-sequence", stderr.getvalue())
        sweep.assert_not_called()

    def test_non_frame_sweep_does_not_require_sequence_binary(self):
        with TemporaryDirectory() as temporary:
            js = _stage_oracle(Path(temporary), CONTRACT_REVISION)
            with patch.object(parity, "_sweep_main", return_value=0) as sweep:
                result = parity.main([
                    "--rust", "/tmp/other-target/debug/noisemaker-rs",
                    "--js", str(js),
                    "--only", "synth/gradient", "--sweep",
                ])
        self.assertEqual(result, 0)
        self.assertIsNone(sweep.call_args.args[0].rust_sequence)

    def test_sequence_timings_require_one_finite_value_per_frame(self):
        self.assertEqual(parity._sequence_timings("[0.1,0.2,0.3]", 3, "Rust"), [0.1, 0.2, 0.3])
        for output in ("[0.1,0.2]", "[0.1,-1,0.3]", "bad"):
            with self.assertRaisesRegex(ValueError, "invalid timings"):
                parity._sequence_timings(output, 3, "Rust")

    def test_sequence_timings_reject_boolean_values_and_empty_input(self):
        # JSON true decodes to int-valued bool, which isfinite() accepts; a
        # timing of true would silently report as 1 second.
        for output in ("[true,0.2,0.3]", "[0.1,false,0.3]"):
            with self.assertRaisesRegex(ValueError, "invalid timings"):
                parity._sequence_timings(output, 3, "Rust")
        with self.assertRaisesRegex(ValueError, "invalid timings"):
            parity._sequence_timings("[true,0.2,0.3]", 3, "Rust")
        # An empty sequence with zero frames is legitimately empty, not invalid.
        self.assertEqual(parity._sequence_timings("[]", 0, "JS"), [])

    def test_stateful_effect_count_must_match_the_planned_frames(self):
        plan = self._plan()
        report = parity._summarize_sweep(self._results(plan), plan, 1, 0.25, 1)
        expected = report["sweep"]["stateful_effects"]
        self.assertEqual(expected, 1)
        for value in (-1, expected + 1, True, 99):
            broken = {**report, "sweep": {**report["sweep"], "stateful_effects": value}}
            with self.assertRaisesRegex(ValueError, "sweep bounds are inconsistent"):
                parity._validate_sweep(broken, plan)

    def test_non_finite_timeout_is_rejected_before_rendering(self):
        with TemporaryDirectory() as temporary:
            js = _stage_oracle(Path(temporary), CONTRACT_REVISION)
            for timeout in ("nan", "inf"):
                with patch.object(parity, "_run") as run, \
                     contextlib.redirect_stderr(io.StringIO()) as stderr:
                    with self.assertRaises(SystemExit) as failure:
                        parity.main([
                            "--rust", "/tmp/other-target/debug/noisemaker-rs",
                            "--js", str(js),
                            "--only", "synth/gradient", "--timeout", timeout,
                        ])
                self.assertEqual(failure.exception.code, 2)
                self.assertIn("timeout/size must be positive", stderr.getvalue())
                run.assert_not_called()


class OracleRevisionTest(unittest.TestCase):
    """The rendered-parity gate fails closed on missing or mismatched oracle snapshots."""

    def stage_oracle(self, revision: str | None) -> Path:
        root = TemporaryDirectory()
        self.addCleanup(root.cleanup)
        return _stage_oracle(Path(root.name), revision)

    def test_missing_snapshot_fails_closed_before_rendering(self):
        with TemporaryDirectory() as temporary:
            js = Path(temporary) / "bin" / "noisemaker-cpu.js"
            with self.assertRaisesRegex(SystemExit, "no generated snapshot"):
                parity._verify_oracle_revision(js)
            with patch.object(parity, "_run") as run, \
                 self.assertRaisesRegex(SystemExit, "no generated snapshot"):
                parity.main([
                    "--rust", "/tmp/noisemaker-rs",
                    "--js", str(js),
                    "--only", "synth/gradient",
                ])
            run.assert_not_called()
            with patch.object(parity, "_sweep_main") as sweep, \
                 self.assertRaisesRegex(SystemExit, "no generated snapshot"):
                parity.main([
                    "--rust", "/tmp/noisemaker-rs",
                    "--js", str(js),
                    "--only", "synth/gradient",
                    "--sweep",
                ])
            sweep.assert_not_called()

    def test_snapshot_without_upstream_revision_fails_closed(self):
        js = self.stage_oracle(None)
        with self.assertRaisesRegex(SystemExit, "declares no UPSTREAM_REVISION"):
            parity._verify_oracle_revision(js)

    def test_mismatched_snapshot_names_both_revisions_for_default_and_sweep(self):
        bad_rev = "0" * 40
        js = self.stage_oracle(bad_rev)
        for argv in (
            ["--check-oracle", "--js", str(js)],
            ["--rust", "/tmp/noisemaker-rs", "--js", str(js), "--only", "synth/gradient"],
            ["--rust", "/tmp/noisemaker-rs", "--js", str(js), "--only", "synth/gradient", "--sweep"],
        ):
            with patch.object(parity, "_run") as run, \
                 patch.object(parity, "_sweep_main") as sweep:
                with self.assertRaises(SystemExit) as raised:
                    parity.main(argv)
            message = str(raised.exception)
            self.assertIn(bad_rev, message)
            self.assertIn(CONTRACT_REVISION, message)
            self.assertIn("does not match the published parameter-contract revision", message)
            run.assert_not_called()
            sweep.assert_not_called()

    def test_matching_snapshot_is_verified_for_default_sweep_and_check_oracle(self):
        js = self.stage_oracle(CONTRACT_REVISION)
        self.assertEqual(parity._verify_oracle_revision(js), js)

        with contextlib.redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(parity.main(["--check-oracle", "--js", str(js)]), 0)
        self.assertIn(f"oracle revision verified: {CONTRACT_REVISION}", stdout.getvalue())

        with patch.object(parity, "_sweep_main", return_value=0) as sweep:
            result = parity.main([
                "--rust", "/tmp/noisemaker-rs",
                "--js", str(js),
                "--only", "synth/gradient",
                "--sweep",
            ])
        self.assertEqual(result, 0)
        sweep.assert_called_once()

        def fake_render(cmd, program, timeout, cwd):
            out_path = Path(cmd[cmd.index("--output") + 1]) if "--output" in cmd else Path(cmd[cmd.index("-o") + 1])
            parity._write_fixture(out_path, 1, 1)
            return ("", 0.01)

        with patch.object(parity, "_run", side_effect=fake_render) as run, \
             contextlib.redirect_stdout(io.StringIO()):
            result = parity.main([
                "--rust", "/tmp/noisemaker-rs",
                "--js", str(js),
                "--only", "synth/gradient",
                "--size", "1",
            ])
        self.assertEqual(result, 0)
        self.assertEqual(run.call_count, 2)

    def test_stale_checkout_fails_even_when_history_reaches_the_contract(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            origin = root / "origin"
            subprocess.run(["git", "init", "-q", "-b", "main", str(origin)], check=True)
            _stage_snapshot_commit(origin, "1faed961be169863e84fd719a4ca85c27a8b1322")
            _stage_snapshot_commit(origin, CONTRACT_REVISION)
            subprocess.run(
                ["git", "clone", "-q", str(origin), str(root / "checkout")], check=True
            )
            stale = subprocess.run(
                ["git", "-C", str(origin), "rev-parse", "HEAD~1"],
                check=True, stdout=subprocess.PIPE,
            ).stdout.decode().strip()
            subprocess.run(
                ["git", "-C", str(root / "checkout"), "checkout", "-q", "--detach", stale],
                check=True,
            )
            js = root / "checkout" / "bin" / "noisemaker-cpu.js"
            self.assertNotEqual(parity._oracle_revision(js), CONTRACT_REVISION)
            with self.assertRaisesRegex(
                SystemExit, "does not match the published parameter-contract revision"
            ):
                parity._verify_oracle_revision(js)


def _stage_oracle(checkout: Path, revision: str | None) -> Path:
    snapshot = checkout / "src" / "effects" / "generated"
    snapshot.mkdir(parents=True, exist_ok=True)
    text = f'export const UPSTREAM_REVISION = "{revision}"\n' if revision is not None else "// no revision\n"
    (snapshot / "upstream-snapshot.js").write_text(text, encoding="utf-8")
    return checkout / "bin" / "noisemaker-cpu.js"


def _stage_snapshot_commit(origin: Path, revision: str) -> None:
    snapshot = origin / "src" / "effects" / "generated"
    snapshot.mkdir(parents=True, exist_ok=True)
    (snapshot / "upstream-snapshot.js").write_text(
        f'export const UPSTREAM_REVISION = "{revision}"\n', encoding="utf-8"
    )
    cli = origin / "bin"
    cli.mkdir(parents=True, exist_ok=True)
    (cli / "noisemaker-cpu.js").write_text("// stub\n", encoding="utf-8")
    env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "test",
        "GIT_AUTHOR_EMAIL": "test@example.invalid",
        "GIT_COMMITTER_NAME": "test",
        "GIT_COMMITTER_EMAIL": "test@example.invalid",
    }
    subprocess.run(["git", "-C", str(origin), "add", "."], check=True, env=env)
    subprocess.run(["git", "-C", str(origin), "commit", "-q", "-m", revision], check=True, env=env)


if __name__ == "__main__":
    unittest.main()
