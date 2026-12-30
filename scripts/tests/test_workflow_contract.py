"""The 2.x branch's workflow contract.

The test jobs run on every push to ``2.x``, and every release, notice or
dispatch job runs only for ``main``. A job runs only for ``main`` when its
condition names ``refs/heads/main`` or a ``workflow_run`` head branch of
``main``, or when every trigger of its workflow is a ``schedule`` (which runs
only from the default branch) or a ``push`` or ``workflow_run`` filtered to
``main`` alone.

The checks read the YAML text directly, because the CI quality job runs this
suite on a bare Python without PyYAML.
"""

import contextlib
from pathlib import Path
import re
import tempfile
import textwrap
import unittest

WORKFLOWS = Path(__file__).resolve().parent.parent.parent / ".github" / "workflows"

# Workflows whose jobs are test jobs, and must run on every 2.x push. A name
# maps to its test jobs, or to None when every job in it is a test job.
TEST_WORKFLOWS = {"ci.yml": None, "export-kit.yml": ["rendered-parity"]}
# Workflows whose jobs release, notify or dispatch, and must run only for
# main. A name maps to its test jobs, which are checked as test jobs above;
# every other job in it must run only for main.
RELEASE_WORKFLOWS = {"export-kit.yml": ["rendered-parity"]}
# Manual-only 2.x export-kit dispatch jobs: never triggered by push or schedule,
# gated on refs/heads/2.x + workflow_dispatch + rendered-parity, and pinned to
# series=2.0.
MANUAL_2X_DISPATCH_JOBS = {"export-kit.yml": ["dispatch-2x"]}

MAIN_ONLY_CONDITIONS = (
    re.compile(r"github\.ref\s*==\s*'refs/heads/main'"),
    re.compile(r"github\.event\.workflow_run\.head_branch\s*==\s*'main'"),
)
# A negated or compared-away main comparison, such as
# `!(github.ref == 'refs/heads/main')`: the job then runs off main.
NOT_MAIN_ONLY_CONDITIONS = (
    re.compile(
        r"(?<![=!<>])!(?!=)\s*[^)]*?(?:github\.ref\s*==\s*'refs/heads/main'"
        r"|github\.event\.workflow_run\.head_branch\s*==\s*'main')"
    ),
    re.compile(r"(?:github\.ref|github\.event\.workflow_run\.head_branch)\s*!=\s*'(?:refs/heads/)?main'"),
)


def _lines(name):
    lines = []
    for raw in (WORKFLOWS / name).read_text(encoding="utf-8").splitlines():
        # A trailing comment is dropped whole: an apostrophe inside it must not
        # keep the comment in the text the gates read.
        raw = re.sub(r"\s+#.*$", "", raw)
        if raw.strip() and not raw.lstrip().startswith("#"):
            lines.append((len(raw) - len(raw.lstrip(" ")), raw.strip()))
    return lines


def _children(lines, start, indent):
    """Return (key, value, index) for each key one level below lines[start]."""
    found = []
    child = None
    for index in range(start + 1, len(lines)):
        depth, text = lines[index]
        if depth <= indent:
            break
        if child is None:
            child = depth
        if depth == child and not text.startswith("- "):
            key, _, value = text.partition(":")
            found.append((key.strip().strip("'\""), value.strip(), index))
    return found


def _block(lines, index):
    """The scalar at lines[index]: inline, or a folded or literal block."""
    depth, text = lines[index]
    value = text.partition(":")[2].strip()
    if value[:1] not in (">", "|"):
        return value
    parts = []
    for later in range(index + 1, len(lines)):
        if lines[later][0] <= depth:
            break
        parts.append(lines[later][1])
    return " ".join(parts)


def _top(lines, key):
    for index, (depth, text) in enumerate(lines):
        if depth == 0 and text.partition(":")[0].strip().strip("'\"") == key:
            return index
    raise AssertionError(f"no top-level {key!r}")


def triggers(name):
    """Map each trigger to its branch filter (None when it has none)."""
    lines = _lines(name)
    start = _top(lines, "on")
    # `on: [push, workflow_dispatch]` is a flow sequence.
    inline = lines[start][1].partition(":")[2].strip()
    if inline.startswith("["):
        return {e.strip().strip("'\""): None for e in inline.strip("[]").split(",") if e.strip()}
    result = {}
    for event, value, index in _children(lines, start, 0):
        branches = None
        for key, inline, child in _children(lines, index, lines[index][0]):
            if key != "branches":
                continue
            if inline.startswith("["):
                branches = [b.strip().strip("'\"") for b in inline.strip("[]").split(",") if b.strip()]
            else:
                branches = []
                for later in range(child + 1, len(lines)):
                    depth, text = lines[later]
                    if depth <= lines[child][0] and not text.startswith("- "):
                        break
                    if text.startswith("- "):
                        branches.append(text[2:].strip().strip("'\""))
        result[event] = branches
    return result


def jobs(name):
    """Map each job to its condition ('' when it has none)."""
    lines = _lines(name)
    start = _top(lines, "jobs")
    result = {}
    for job, _, index in _children(lines, start, 0):
        condition = ""
        for key, _, child in _children(lines, index, lines[index][0]):
            if key == "if":
                condition = _block(lines, child)
        result[job] = condition
    return result


def runs_only_for_main(name, condition):
    # A condition with an alternative can hold outside main, so only the
    # triggers can make such a job main-only. A negated main comparison holds
    # off main whatever the triggers say.
    if any(pattern.search(condition) for pattern in NOT_MAIN_ONLY_CONDITIONS):
        return False
    if "||" not in condition and any(pattern.search(condition) for pattern in MAIN_ONLY_CONDITIONS):
        return True
    for event, branches in triggers(name).items():
        if event == "schedule":
            continue
        if event in ("push", "workflow_run") and branches == ["main"]:
            continue
        return False
    # With no triggers at all nothing proves the job main-only.
    return bool(triggers(name))


class WorkflowContractTest(unittest.TestCase):
    def test_the_test_jobs_run_on_every_2x_push(self):
        for name, test_jobs in TEST_WORKFLOWS.items():
            with self.subTest(workflow=name):
                found = triggers(name)
                # A push trigger with no branch filter runs on every branch.
                self.assertTrue(
                    "push" in found and (found["push"] is None or "2.x" in found["push"]),
                    f"{name} does not run on a 2.x push",
                )
                for job, condition in jobs(name).items():
                    if test_jobs is not None and job not in test_jobs:
                        continue
                    self.assertTrue(
                        "refs/heads/main" not in condition or "refs/heads/2.x" in condition,
                        f"{name} job {job} runs only for main: {condition}",
                    )

    def test_every_release_notice_or_dispatch_job_runs_only_for_main(self):
        for name, test_jobs in RELEASE_WORKFLOWS.items():
            manual_2x = set(MANUAL_2X_DISPATCH_JOBS.get(name, []))
            with self.subTest(workflow=name):
                found = {
                    job: condition
                    for job, condition in jobs(name).items()
                    if job not in test_jobs and job not in manual_2x
                }
                self.assertTrue(found, f"{name} has no release, notice or dispatch jobs")
                for job, condition in found.items():
                    self.assertTrue(runs_only_for_main(name, condition), f"{name} job {job} can run outside main")

    def test_manual_2x_dispatch_jobs_run_only_on_2x_workflow_dispatch(self):
        for name, job_names in MANUAL_2X_DISPATCH_JOBS.items():
            found = jobs(name)
            text = (WORKFLOWS / name).read_text(encoding="utf-8")
            for job in job_names:
                with self.subTest(workflow=name, job=job):
                    self.assertIn(job, found, f"{name} has no job {job}")
                    cond = found[job]
                    self.assertNotIn("||", cond, f"{name} job {job} condition has alternative: {cond}")
                    self.assertRegex(cond, r"github\.event_name\s*==\s*'workflow_dispatch'")
                    self.assertRegex(cond, r"github\.ref\s*==\s*'refs/heads/2\.x'")
                    self.assertIn("needs: rendered-parity", text)
                    self.assertIn("-f series=2.0", text)

    def test_the_contract_reader_finds_every_workflow_trigger_and_job(self):
        for name in {**TEST_WORKFLOWS, **RELEASE_WORKFLOWS}:
            with self.subTest(workflow=name):
                self.assertTrue(triggers(name), f"no triggers read from {name}")
                self.assertTrue(jobs(name), f"no jobs read from {name}")
        for name, test_jobs in {**TEST_WORKFLOWS, **RELEASE_WORKFLOWS}.items():
            for job in test_jobs or []:
                self.assertIn(job, jobs(name), f"{name} has no job {job}")
        self.assertIn("dispatch", jobs("export-kit.yml"))
        self.assertIn("dispatch-2x", jobs("export-kit.yml"))
        self.assertIn("push", triggers("ci.yml"))
        self.assertIn("push", triggers("export-kit.yml"))


@contextlib.contextmanager
def workflow_text(text):
    """Read one synthetic workflow while ``WORKFLOWS`` points at it."""
    original = globals()["WORKFLOWS"]
    with tempfile.TemporaryDirectory() as directory:
        (Path(directory) / "synthetic.yml").write_text(textwrap.dedent(text), encoding="utf-8")
        globals()["WORKFLOWS"] = Path(directory)
        try:
            yield "synthetic.yml"
        finally:
            globals()["WORKFLOWS"] = original


class WorkflowContractEdgeCaseTest(unittest.TestCase):
    """Boundaries of the readers, and the gates that lean on them."""

    def test_a_block_sequence_at_the_parent_indent_is_a_branch_filter(self):
        # A YAML block sequence may sit at the indent of its `branches:` key.
        # Read as an empty filter, it would pass a main-only push for every
        # branch.
        for indent in ("", "  "):
            with self.subTest(indent=len(indent)):
                with workflow_text(
                    f"""\
                    on:
                      push:
                        branches:
                    {indent}- main
                    {indent}- 2.x
                    jobs:
                      build:
                        runs-on: ubuntu-latest
                    """
                ) as name:
                    self.assertEqual(triggers(name), {"push": ["main", "2.x"]})

    def test_a_block_sequence_stops_at_its_next_sibling(self):
        with workflow_text(
            """\
            on:
              push:
                branches:
                  - main
                paths:
                  - "src/**"
              pull_request:
                branches: [2.x]
            jobs:
              build:
                runs-on: ubuntu-latest
            """
        ) as name:
            self.assertEqual(triggers(name), {"push": ["main"], "pull_request": ["2.x"]})

    def test_a_negated_main_condition_is_not_main_only(self):
        # The job runs off main, so neither the condition nor the 2.x push
        # trigger may call it main-only.
        for condition in (
            "${{ !(github.ref == 'refs/heads/main') }}",
            "!(github.ref == 'refs/heads/main')",
            "${{\n  !(\n    github.ref == 'refs/heads/main')\n}}",
            "${{ !(github.event_name == 'push' && github.ref == 'refs/heads/main') }}",
        ):
            with self.subTest(condition=condition):
                with workflow_text(
                    "on:\n"
                    "  push:\n"
                    "    branches: [main, 2.x]\n"
                    "jobs:\n"
                    "  release:\n"
                    "    if: >-\n"
                    + textwrap.indent(condition, " " * 6)
                    + "\n    runs-on: ubuntu-latest\n"
                ) as name:
                    self.assertFalse(runs_only_for_main(name, jobs(name)["release"]))

    def test_a_condition_naming_main_runs_only_for_main(self):
        for condition in (
            "github.ref == 'refs/heads/main'",
            "github.event_name == 'push' && github.ref == 'refs/heads/main'",
            "github.ref=='refs/heads/main'",
            "github.event.workflow_run.head_branch == 'main'",
            "${{ github.event_name != 'push' && github.ref == 'refs/heads/main' }}",
        ):
            with self.subTest(condition=condition):
                with workflow_text(
                    "on:\n"
                    "  workflow_dispatch:\n"
                    "jobs:\n"
                    "  release:\n"
                    "    if: >-\n"
                    + textwrap.indent(condition, " " * 6)
                    + "\n    runs-on: ubuntu-latest\n"
                ) as name:
                    self.assertTrue(runs_only_for_main(name, jobs(name)["release"]))

    def test_a_line_comment_after_a_main_condition_leaves_the_job_main_only(self):
        # A commented-out 2.x comparison must not reach the condition.
        with workflow_text(
            """\
            on:
              push:
                branches: [main]
            jobs:
              release:
                if: github.ref == 'refs/heads/main'  # not 'refs/heads/2.x' yet
                runs-on: ubuntu-latest
            """
        ) as name:
            self.assertNotIn("2.x", jobs(name)["release"])
            self.assertTrue(runs_only_for_main(name, jobs(name)["release"]))

    def test_every_job_and_trigger_under_the_keys_is_read(self):
        with workflow_text(
            """\
            on:
              push:
                branches: [main]
              pull_request:
            jobs:
              first:
                runs-on: ubuntu-latest
              second:
                if: github.ref == 'refs/heads/main'
                runs-on: ubuntu-latest
            """
        ) as name:
            self.assertEqual(triggers(name), {"push": ["main"], "pull_request": None})
            self.assertEqual(jobs(name), {"first": "", "second": "github.ref == 'refs/heads/main'"})

    def test_a_flow_sequence_of_triggers_is_read(self):
        with workflow_text(
            """\
            on: [push, workflow_dispatch]
            jobs:
              release:
                if: github.event_name != 'push'
                runs-on: ubuntu-latest
            """
        ) as name:
            self.assertEqual(triggers(name), {"push": None, "workflow_dispatch": None})
            self.assertFalse(runs_only_for_main(name, jobs(name)["release"]))

    def test_a_workflow_with_no_triggers_proves_no_gate(self):
        # An empty `on:` block reads as no triggers; an empty trigger map must
        # not certify a job main-only by default.
        with workflow_text(
            """\
            on:
            jobs:
              release:
                if: github.event_name != 'push'
                runs-on: ubuntu-latest
            """
        ) as name:
            self.assertEqual(triggers(name), {})
            self.assertFalse(runs_only_for_main(name, jobs(name)["release"]))

    def test_the_live_workflows_keep_their_gates(self):
        # The reader bugs above would have let a main-only job run on 2.x.
        self.assertEqual(triggers("export-kit.yml")["push"], ["main", "2.x"])
        self.assertFalse(runs_only_for_main("export-kit.yml", jobs("export-kit.yml")["rendered-parity"]))
        self.assertTrue(runs_only_for_main("export-kit.yml", jobs("export-kit.yml")["dispatch"]))
        self.assertFalse(runs_only_for_main("export-kit.yml", jobs("export-kit.yml")["dispatch-2x"]))
        self.assertEqual(sorted(jobs("export-kit.yml")), ["dispatch", "dispatch-2x", "rendered-parity"])
        self.assertEqual(sorted(jobs("ci.yml")), ["catalog-smoke", "parity-windows", "quality", "sweep", "test-and-package"])
        for name in ("ci.yml", "export-kit.yml"):
            with self.subTest(workflow=name):
                self.assertIn("push", triggers(name))
                self.assertIn("2.x", triggers(name)["push"])


if __name__ == "__main__":
    unittest.main()
