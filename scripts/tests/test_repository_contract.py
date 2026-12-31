"""Checks that the README and the export-kit workflow keep their contracts.

The workflow checks read the YAML text directly, because the CI quality job
runs this suite on a bare Python without PyYAML.
"""

from pathlib import Path
import re
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent.parent
REPO_URL = "https://github.com/noisefactorllc/noisemaker-for-rust"
# Every checkout of the JavaScript CPU oracle reads its revision from this
# tracked file, through the step that reads it into steps.oracle.
ORACLE_REVISION_FILE = "scripts/cpu-oracle-revision"
ORACLE_PIN = r"repository: noisefactorllc/noisemaker-for-cpu\n\s+ref: \$\{\{ steps\.oracle\.outputs\.revision \}\}\n"
ORACLE_READ = r"id: oracle\n(?:.*\n)*?.*< scripts/cpu-oracle-revision\)\n"


def top_level_block(text, key):
    """Return the lines under a top-level YAML key, up to the next top-level key."""
    lines = text.splitlines()
    start = lines.index(f"{key}:")
    block = []
    for line in lines[start + 1 :]:
        if line and not line.startswith((" ", "#")):
            break
        block.append(line)
    return block


def nested_block(lines, key, indent):
    """Return the lines under `key:` at the given indent, up to its next sibling."""
    prefix = " " * indent
    start = lines.index(f"{prefix}{key}:")
    block = []
    for line in lines[start + 1 :]:
        stripped = line.lstrip(" ")
        if stripped and not stripped.startswith("#") and len(line) - len(stripped) <= indent:
            break
        block.append(line)
    return block




def steps(lines):
    """Each `      - ` step of a job, as the text of its lines."""
    found = []
    for line in lines:
        if line.startswith("      - "):
            found.append([line])
        elif found and (line.startswith("        ") or not line.strip()):
            found[-1].append(line)
    return ["\n".join(step) for step in found]

ORACLE_SHELL = "bash"
QUOTED = re.compile(r'"(?:\\.|[^"\\])*"|\'[^\']*\'')
SUBSTITUTION = re.compile(r"\$\([^()]*\)|\$\{[^}]*\}|`[^`]*`")
HEREDOC = re.compile(r"<<-?\s*[\"']?([A-Za-z_][A-Za-z0-9_]*)[\"']?")
SPLIT = re.compile(r"&&|\|\||[;|&]")


def mask_substitutions(line):
    """Blank the inside of `$(...)`, `${...}` and backticks, keeping one word.

    A substitution holds spaces of its own, and its `exit` runs in a subshell,
    so neither its words nor its statuses belong to the enclosing command.
    """
    while True:
        masked = SUBSTITUTION.sub("eval $X" if "eval" in line else "$X", line)
        if masked == line:
            return masked
        line = masked


def shell_code(body, substitutions=True, keep_quotes=False):
    """The executable text of a `run:` block, one string per line.

    Comments, quoted strings, substitutions and heredoc bodies are masked, so
    a message that merely mentions `exit 1` or `revision=` is not read as
    shell, and `$(< file)` still parses as one word. Pass
    `substitutions=False` to keep a redirect that sits inside `$(...)`, and
    `keep_quotes=True` to keep the text of a quoted argument for `eval`.
    """
    code, heredoc = [], None
    for raw in body.splitlines():
        line = raw if keep_quotes else QUOTED.sub('""', raw)
        if substitutions:
            line = mask_substitutions(line)
        if heredoc is not None:
            code.append("")
            if line.strip() == heredoc:
                heredoc = None
            continue
        line = line.split("#", 1)[0]
        if (match := HEREDOC.search(line)):
            heredoc = match.group(1)
        code.append(line)
    return code


KEYWORDS = ("then", "do", "else", "elif", "if", "while", "until", "!")
REDIRECT = re.compile(r"(?:\d*|&)[<>]+\s*&?\s*[^\s;|&]*")


def strip_redirects(segment):
    """Drop `>file`, `2>&1`, `< file` and friends so they are not read as words."""
    return REDIRECT.sub(" ", segment)


def command_words(segment):
    """The argv words of one simple command, once leading keywords and `{`/`(` are gone."""
    segment = strip_redirects(segment).strip()
    while segment[:1] and segment[0] in "{(":
        segment = segment[1:].strip()
    words = segment.split()
    while words and words[0] in KEYWORDS:
        words.pop(0)
    return words


def simple_commands(line):
    """The simple commands of one line, split on `;`, `&&`, `||` and bare `|`."""
    found = []
    for part in SPLIT.split(line):
        words = command_words(part)
        if words:
            found.append(" ".join(words))
    return found


ASSIGNMENT = re.compile(r"([A-Za-z_][A-Za-z0-9_]*)(?:\+)?=(.*)\Z", re.S)
# `export revision=x`, `read -r revision`, `printf -v revision`, `eval revision=x`
BINDING_HEADS = ("export", "declare", "local", "typeset", "readonly")
# An argument that only sets an option, or is the value of one, binds nothing.
OPTION_VALUE = re.compile(r"(?:-d|-n|-p|-t|-u|-a|-i|-v|-x|-r|-s|\d+)\Z")
assign = ASSIGNMENT.match


def write_targets(segment):
    """The names one simple command binds, in order, so a double bind counts twice.

    A quoted argument is kept here, because `eval "revision=<sha>"` and
    `printf -v revision` bind through a word that the shell code mask blanks.
    """
    words = [word for word in segment.split() if word.strip("\"'")]
    if not words:
        return []
    names = []
    if assign(words[0]):
        for word in words:  # `a=1 b=2 cmd` binds both before the command runs
            if not (match := assign(word)):
                break
            names.append(match.group(1))
        return names
    head, rest = words[0], words[1:]
    plain = [word for word in rest if not word.startswith("-") and not OPTION_VALUE.match(word)]
    if head in BINDING_HEADS:
        names += [match.group(1) for word in plain if (match := assign(word))]
    elif head in ("read", "unset"):  # `read -r -d '' revision`
        names += plain
    elif head == "printf" and "-v" in rest:
        names += rest[rest.index("-v") + 1 :][:1]
    return names


def evaled(line):
    """The argument of a leading `eval`, as one line of shell, or "".

    `eval "revision=<sha>"` binds after the mask has already run, so the
    argument is re-read as shell. The quotes are gone, which is what the
    shell does too, so `$(...)` inside `eval` is scanned as source.
    """
    match = re.match(r"\s*eval\s+(.+)\Z", line, re.S)
    if not match:
        return ""
    return match.group(1).replace('"', "").replace("'", "")


def writes(body, name):
    """How many times `body` binds `name`; the tracked read is one.

    `revision=<sha> revision=<sha>` counts twice, because the last wins, and a
    bind hidden in `eval` or `printf -v` counts at all.
    """
    quoted = shell_code(body, keep_quotes=True)
    total = 0
    for line in quoted:
        for segment in simple_commands(line):
            total += write_targets(segment).count(name)
        # a bind inside `eval "..."` reaches the shell after the mask ran
        if re.match(r"\s*eval\s", line) and (found := evaled(line)):
            total += writes(found, name)
    return total


def exit_statuses(body):
    """The statuses of the `exit` commands in `body`, ignoring quoted text."""
    statuses = []
    for line in shell_code(body):
        for segment in simple_commands(line):
            if (match := re.match(r"exit\s+(-?[0-9]+)\b", segment)):
                statuses.append(int(match.group(1)))
    return statuses


def reads_tracked_revision(body, rel=ORACLE_REVISION_FILE):
    """The step feeds `rel` to something on stdin: `< file` or `$(< file)`.

    The path must end where `rel` ends, so a sibling such as
    `scripts/cpu-oracle-revision.bak` is not read as the tracked file.
    """
    text = "\n".join(shell_code(body, substitutions=False))
    return bool(re.search(r"(?:<|\$\()\s*(?:\./)?" + re.escape(rel) + r"(?![-./\w])", text))


def guard_precedes_read(body):
    """The guard that rejects a bad revision is not reached after the read.

    The shipped guard lives in the same line as an `exit`, so a `run:` block
    whose only guard sits before the read can never fail the step.
    """
    read_at = [index for index, line in enumerate(shell_code(body, substitutions=False)) if "<" in line]
    guard_at = [index for index, line in enumerate(shell_code(body)) if "exit" in line]
    if not read_at or not guard_at:
        return True  # the missing read or guard is already its own problem
    return min(guard_at) > min(read_at)


def tracked_file_problem(root, rel):
    """Why `rel` cannot be trusted as the tracked revision file, or None."""
    path = Path(rel)
    if not rel or path.is_absolute() or ".." in path.parts:
        return f"{rel!r} is not a plain repository-relative path"
    target = Path(root) / path
    if not target.exists():
        return f"{rel} does not exist"
    if not target.is_file():
        return f"{rel} is not a regular file"
    if not target.resolve().is_relative_to(Path(root).resolve()):
        return f"{rel} resolves outside the repository"
    return None


# Every shape that appends to the output file: a redirect, or `tee -a` with the
# path last. A bare mention of `$GITHUB_OUTPUT` in a message is neither.
OUTPUT_APPEND = re.compile(
    r"(?:>>?|\btee\b(?:\s+-{1,2}[A-Za-z-]+)*)\s*\\?['\"]?\$\{?GITHUB_OUTPUT\b"
)
# A program that opens the output file itself reaches it through a quoted word,
# so only the file handle and the call are matched, not any message text.
OUTPUT_PROGRAM = re.compile(
    r"\bopen\s*\(\s*['\"]?[^)]*GITHUB_OUTPUT[^)]*\)[^;]*\bwrite(?:lines)?\b"
)
REVISION_VALUE = re.compile(r"\$\{?revision\}?")


def output_writes(body):
    """The text of every write into `$GITHUB_OUTPUT`, heredoc bodies included.

    GitHub keeps the last value written for an output, so each write here is a
    candidate to repoint the oracle, and the shape of the write (`>>`, `tee`,
    heredoc, or a program's own `open(...).write`) does not matter.
    """
    lines = body.splitlines()
    found, index = [], 0
    while index < len(lines):
        line = "" if lines[index].lstrip().startswith("#") else lines[index].split("#", 1)[0]
        index += 1
        if "GITHUB_OUTPUT" not in line or not (OUTPUT_APPEND.search(line) or OUTPUT_PROGRAM.search(line)):
            continue
        text = line
        if (match := HEREDOC.search(line)):
            body_lines = []
            while index < len(lines) and lines[index].strip() != match.group(1):
                body_lines.append(lines[index])
                index += 1
            index += 1
            text = "\n".join([line, *body_lines])
        found.append(text)
    return found


def export_problem(body):
    """Why the block's `$GITHUB_OUTPUT` writes do not publish exactly one revision.

    The contract is one write, whose value is the `$revision` the step read: a
    second write through any shape silently repoints the oracle, and a write of
    a literal SHA pins it whatever the tracked file holds.
    """
    written = output_writes(body)
    if not written:
        return "the step does not export the revision it read"
    if any(not REVISION_VALUE.search(text) for text in written):
        return "the step also writes a fixed value to $GITHUB_OUTPUT"
    if len(written) > 1:
        return "the step writes more than one revision to $GITHUB_OUTPUT"
    return None


GUARD_EXIT = re.compile(r"\bexit\s+-?[1-9][0-9]*\b")
IF_THEN = re.compile(r"\bif\b\s*(.*?);?\s*\bthen\b", re.S)


def inverted_guard(body):
    """Why the guard exits when the revision is good, so a bad one passes, or None.

    The tracked guard is `[[ ... ]] || { exit 1; }`: its `exit` runs when the
    test fails. A `[[ ... ]] && { exit 1; }` guard, or an `if` over an
    un-negated test, runs the same `exit` when the test succeeds, which fails a
    valid revision and passes an invalid one.
    """
    for line in shell_code(body):
        if not GUARD_EXIT.search(line):
            continue
        # `if <test>; then exit 1; fi` guards only through the `then` branch;
        # an `exit` in the `else` branch runs for a FAILING test, which is right.
        if (match := IF_THEN.search(line)):
            condition = match.group(1)
            then_branch = line[match.end() :].split("else", 1)[0]
            if GUARD_EXIT.search(then_branch) and "!" not in condition:
                return "the guard exits when the revision is valid instead of when it is not"
            continue
        parts = re.split(r"(&&|\|\|)", line)
        for index, part in enumerate(parts):
            if not GUARD_EXIT.search(part):
                continue
            operator = parts[index - 1] if index else None
            condition = parts[index - 2] if index >= 2 else ""
            if operator == "&&" and "!" not in condition:
                return "the guard exits when the revision is valid instead of when it is not"
    return None


def oracle_step_problems(step):
    """What this oracle step must do to keep `steps.oracle` on the tracked revision."""
    problems = []
    if "id: oracle" not in step:
        problems.append("the step is not the one exposing steps.oracle")
    if (match := re.search(r"^\s*shell:\s*(\S+)\s*$", step, re.M)) is None or match.group(1) != ORACLE_SHELL:
        problems.append(f"the step does not run under {ORACLE_SHELL}")
    if "run: |" not in step:
        problems.append("the step has no run block")
        return problems
    body = step.split("run: |", 1)[1]
    if not reads_tracked_revision(body):
        problems.append(f"the step does not read {ORACLE_REVISION_FILE}")
    if writes(body, "revision") != 1:
        problems.append("the step binds $revision more than the tracked read")
    if not [status for status in exit_statuses(body) if status]:
        problems.append("a revision that fails the guard does not fail the step")
    if (inverted := inverted_guard(body)):
        problems.append(inverted)
    if not guard_precedes_read(body):
        problems.append("the guard runs before the revision it checks exists")
    if export_problem(body):
        problems.append(export_problem(body))
    return problems


class OracleStepTest(unittest.TestCase):
    """`id: oracle` must publish the revision the tracked file holds, and nothing else.

    The checks below read the shell of the step, so an edit that pins a literal
    SHA, hides the guard behind a message, or stops reading the tracked file
    fails here instead of shipping a repointed oracle.
    """

    TRACKED = "revision=$(tr -d '\\r\\n' < scripts/cpu-oracle-revision)"
    GUARD = '[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || { echo "::error::bad"; exit 1; }'
    EXPORT = 'echo "revision=$revision" >> "$GITHUB_OUTPUT"'

    def problems(self, *commands, shell="bash"):
        """The problems of a step whose run block is `commands`, under `shell`."""
        step = (
            "      - name: Read the pinned JavaScript CPU oracle revision\n"
            "        id: oracle\n"
            f"        shell: {shell}\n"
            "        run: |\n" + "".join(f"          {line}\n" for line in commands)
        )
        return oracle_step_problems(step)

    def test_the_workflow_step_is_the_one_the_helper_accepts(self):
        for name, job in (
            ("ci.yml", "parity-windows"),
            ("ci.yml", "catalog-smoke"),
            ("ci.yml", "sweep"),
            ("export-kit.yml", "rendered-parity"),
        ):
            with self.subTest(workflow=name, job=job):
                text = (ROOT / ".github" / "workflows" / name).read_text(encoding="utf-8")
                found = [step for step in steps(nested_block(top_level_block(text, "jobs"), job, 2)) if "id: oracle" in step]
                self.assertEqual(len(found), 1, f"{name} {job} must have one oracle step")
                self.assertEqual(oracle_step_problems(found[0]), [], f"{name} {job}")

    def test_the_shipped_step_shape_is_clean(self):
        self.assertEqual(self.problems(self.TRACKED, self.GUARD, self.EXPORT), [])

    def test_a_read_of_a_foreign_or_absent_file_is_a_problem(self):
        for read in (
            "revision=$(tr -d '\\r\\n' < oracle/revision)",
            'revision="0000000000000000000000000000000000000000"',
        ):
            with self.subTest(read=read):
                self.assertIn(
                    "the step does not read scripts/cpu-oracle-revision",
                    self.problems(read, self.GUARD, self.EXPORT),
                )

    def test_a_rebind_after_the_read_is_a_problem_however_it_is_written(self):
        pinned = "9f2c0d1e5b6a7c8d9e0f1a2b3c4d5e6f7a8b9c0d"
        for rebind in (
            f"revision={pinned}",  # next line
            f"revision={pinned} revision={pinned}",  # twice, same line
            f"{self.TRACKED} revision={pinned}",  # joined to the read by a space
            f"{self.TRACKED}; export revision={pinned}",  # joined by `;`
            f"{self.TRACKED} && revision={pinned}",  # joined by `&&`
            f"revision=$(printf %s {pinned})",  # substitution
            f"export revision={pinned}",
            f"revision+={pinned}",
            f"printf -v revision %s {pinned}",
            "unset revision",
            f"read -r -d '' revision <<< {pinned}",
            f"declare -x revision={pinned}",
            f"readonly revision={pinned}",
        ):
            with self.subTest(rebind=rebind):
                body = rebind if rebind.startswith(self.TRACKED) else f"{self.TRACKED}\n{rebind}"
                self.assertGreater(writes(body + "\n", "revision"), 1)
                self.assertIn(
                    "the step binds $revision more than the tracked read",
                    self.problems(body),
                )

    def test_the_reads_own_line_is_a_single_bind(self):
        for line in (
            self.TRACKED,
            "revision=$(tr -d '\\r\\n' < scripts/cpu-oracle-revision)\n",
            "revision=$(< scripts/cpu-oracle-revision)\n",
            "revision=$(cat scripts/cpu-oracle-revision)\n",
        ):
            with self.subTest(line=line):
                self.assertEqual(writes(line, "revision"), 1)
        self.assertEqual(writes("read -r revision < scripts/cpu-oracle-revision\n", "revision"), 1)
        self.assertEqual(writes("printf -v revision %s ok\n", "revision"), 1)
        self.assertNotIn("revision", write_targets('echo "revision=x"'))
        self.assertNotIn("revision", write_targets("echo revision=x"))

    def test_a_message_that_mentions_a_bind_or_an_exit_is_not_shell(self):
        message = f'echo "revision={self.TRACKED} and exit 1"'
        self.assertEqual(writes(self.TRACKED + "\n" + message + "\n", "revision"), 1)
        self.assertEqual(self.problems(self.TRACKED, self.GUARD, self.EXPORT, message), [])
        self.assertEqual(exit_statuses('echo "exit 1"'), [])
        self.assertEqual(exit_statuses("echo exit 1"), [])

    def test_a_second_export_line_repoints_the_oracle(self):
        """GitHub keeps the last value written for an output, so one line is the contract."""
        pinned = "9f2c0d1e5b6a7c8d9e0f1a2b3c4d5e6f7a8b9c0d"
        for extra, expected in (
            (f'echo "revision={pinned}" >> "$GITHUB_OUTPUT"', "the step also writes a fixed value to $GITHUB_OUTPUT"),
            ('echo "revision=$revision" >> "$GITHUB_OUTPUT"', "the step writes more than one revision to $GITHUB_OUTPUT"),
            (f'echo "revision={pinned}" >>"$GITHUB_OUTPUT"', "the step also writes a fixed value to $GITHUB_OUTPUT"),
        ):
            with self.subTest(extra=extra):
                self.assertIn(expected, self.problems(self.TRACKED, self.GUARD, self.EXPORT, extra))
        # the shipped shape, and a GITHUB_OUTPUT that is only ever read, stay clean
        self.assertIsNone(export_problem(f"{self.EXPORT}\n"))
        self.assertEqual(
            self.problems(self.TRACKED, self.GUARD, self.EXPORT, 'echo "wrote $GITHUB_OUTPUT"'),
            [],
        )

    def test_every_shape_that_appends_to_the_output_counts_as_a_write(self):
        """`>>`, `tee`, a heredoc and a program's own write all repoint the oracle."""
        pinned = "9f2c0d1e5b6a7c8d9e0f1a2b3c4d5e6f7a8b9c0d"
        fixed = (
            f'printf "revision=%s" {pinned} | tee -a "$GITHUB_OUTPUT"',
            f'cat >> "$GITHUB_OUTPUT" <<EOF\nrevision={pinned}\nEOF',
            f'''python3 -c 'import os; open(os.environ["GITHUB_OUTPUT"], "a").write("revision={pinned}\\n")' ''',
        )
        for line in fixed:
            with self.subTest(shape=line):
                self.assertEqual(len(output_writes(line)), 1)
                self.assertEqual(export_problem(line), "the step also writes a fixed value to $GITHUB_OUTPUT")
                # after the clean export it is a second write, whatever its shape
                self.assertIn(
                    "the step also writes a fixed value to $GITHUB_OUTPUT",
                    self.problems(self.TRACKED, self.GUARD, self.EXPORT, line),
                )

    def test_a_second_write_through_another_shape_is_still_a_second_write(self):
        second = 'echo "revision=$revision" | tee -a "$GITHUB_OUTPUT"'
        body = f"{self.EXPORT}\n{second}\n"
        self.assertEqual(len(output_writes(body)), 2)
        self.assertEqual(export_problem(body), "the step writes more than one revision to $GITHUB_OUTPUT")
        self.assertIn(
            "the step writes more than one revision to $GITHUB_OUTPUT",
            self.problems(self.TRACKED, self.GUARD, self.EXPORT, second),
        )

    def test_a_tee_or_heredoc_export_of_the_read_revision_publishes_it(self):
        for export in (
            self.EXPORT,
            'echo "revision=$revision" | tee -a "$GITHUB_OUTPUT"',
            'printf "revision=%s\\n" "$revision" >> "$GITHUB_OUTPUT"',
            'cat >> "$GITHUB_OUTPUT" <<EOF\nrevision=$revision\nEOF',
        ):
            with self.subTest(export=export):
                self.assertIsNone(export_problem(export))
                self.assertEqual(self.problems(self.TRACKED, self.GUARD, export), [])

    def test_a_mention_of_the_output_file_is_not_a_write(self):
        for line in (
            'echo "see $GITHUB_OUTPUT"',
            'echo "wrote ${GITHUB_OUTPUT}"',
            "  # echo \"revision=$revision\" >> \"$GITHUB_OUTPUT\"",
        ):
            with self.subTest(line=line):
                self.assertEqual(output_writes(line), [])
        self.assertIsNone(export_problem(f'{self.EXPORT}\necho "wrote $GITHUB_OUTPUT"\n'))
        self.assertEqual(export_problem('echo "no output here"\n'), "the step does not export the revision it read")

    def test_a_guard_that_exits_on_a_valid_revision_is_not_a_guard(self):
        """`&&` runs the guard's `exit` when the test passes, so a bad SHA ships."""
        for guard in (
            '[[ "$revision" =~ ^[0-9a-f]{40}$ ]] && { echo "::error::bad"; exit 1; }',
            '[[ "$revision" =~ ^[0-9a-f]{40}$ ]] && exit 1',
            'if [[ "$revision" =~ ^[0-9a-f]{40}$ ]]; then echo bad; exit 1; fi',
        ):
            with self.subTest(guard=guard):
                self.assertIsNotNone(inverted_guard(guard))
                self.assertIn(
                    "the guard exits when the revision is valid instead of when it is not",
                    self.problems(self.TRACKED, guard, self.EXPORT),
                )
        for guard in (
            self.GUARD,
            '[[ ! "$revision" =~ ^[0-9a-f]{40}$ ]] && exit 1',
            'if [[ ! $revision =~ ^[0-9a-f]{40}$ ]]; then exit 1; fi',
            'if [[ $revision =~ ^[0-9a-f]{40}$ ]]; then echo ok; fi',
        ):
            with self.subTest(guard=guard):
                self.assertIsNone(inverted_guard(guard))
                self.assertNotIn(
                    "the guard exits when the revision is valid instead of when it is not",
                    self.problems(self.TRACKED, guard, self.EXPORT),
                )
        # a message that mentions a failing exit is not a guard
        self.assertIsNone(inverted_guard('echo "exit 1 if the revision is good"'))
        self.assertIsNone(inverted_guard("echo exit 1"))

    def test_a_longer_name_beside_the_tracked_file_is_not_the_tracked_file(self):
        for read in (
            "revision=$(tr -d '\\r\\n' < scripts/cpu-oracle-revision.bak)",
            "revision=$(tr -d '\\r\\n' < scripts/cpu-oracle-revision-old)",
            "revision=$(tr -d '\\r\\n' < scripts/cpu-oracle-revision/other)",
            "revision=$(< scripts/cpu-oracle-revision2)",
        ):
            with self.subTest(read=read):
                self.assertFalse(reads_tracked_revision(read))
                self.assertIn(
                    "the step does not read scripts/cpu-oracle-revision",
                    self.problems(read, self.GUARD, self.EXPORT),
                )
        for read in (
            self.TRACKED,
            "revision=$(< scripts/cpu-oracle-revision)",
            "revision=$(tr -d '\\r\\n' <scripts/cpu-oracle-revision)",
            "revision=$(tr -d '\\r\\n' < scripts/cpu-oracle-revision 2>/dev/null)",
        ):
            with self.subTest(read=read):
                self.assertTrue(reads_tracked_revision(read))

    def test_an_eval_that_binds_the_revision_is_a_rebind(self):
        pinned = "9f2c0d1e5b6a7c8d9e0f1a2b3c4d5e6f7a8b9c0d"
        for rebind in (f'eval "revision={pinned}"', f"eval revision={pinned}", f'eval >/dev/null "revision={pinned}"'):
            with self.subTest(rebind=rebind):
                self.assertEqual(writes(self.TRACKED + "\n" + rebind + "\n", "revision"), 2)
                self.assertIn("the step binds $revision more than the tracked read", self.problems(self.TRACKED, rebind, self.GUARD, self.EXPORT))
        # an eval that only reads the revision is not a bind
        self.assertEqual(writes(self.TRACKED + '\neval "echo $revision"\n', "revision"), 1)

    def test_a_guard_that_runs_before_the_read_cannot_fail_the_step(self):
        self.assertFalse(guard_precedes_read(f"{self.GUARD}\n{self.TRACKED}\n"))
        self.assertTrue(guard_precedes_read(f"{self.TRACKED}\n{self.GUARD}\n"))
        self.assertIn(
            "the guard runs before the revision it checks exists",
            self.problems(self.GUARD, self.TRACKED, self.EXPORT),
        )
        # a `run:` block with no guard at all reports the missing exit, not the order
        self.assertTrue(guard_precedes_read(self.TRACKED + "\n"))

    def test_a_guard_that_only_echoes_does_not_fail_the_step(self):
        soft = '[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || echo "::error::bad"'
        self.assertEqual(
            self.problems(self.TRACKED, soft, self.EXPORT),
            ["a revision that fails the guard does not fail the step"],
        )
        for quiet in (
            self.GUARD,
            '[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || {\n  echo "::error::bad"\n  exit 1\n}',
            "if [[ ! $revision =~ ^[0-9a-f]{40}$ ]]; then exit 1; fi",
        ):
            with self.subTest(quiet=quiet):
                self.assertEqual(self.problems(self.TRACKED, quiet, self.EXPORT), [])

    def test_the_step_must_stay_under_bash(self):
        self.assertEqual(self.problems(self.TRACKED, self.GUARD, self.EXPORT, shell="pwsh"), ["the step does not run under bash"])
        self.assertEqual(oracle_step_problems("      - name: no oracle here\n        run: |\n          echo hi\n"), [
            "the step is not the one exposing steps.oracle",
            "the step does not run under bash",
            "the step does not read scripts/cpu-oracle-revision",
            "the step binds $revision more than the tracked read",
            "a revision that fails the guard does not fail the step",
            "the step does not export the revision it read",
        ])


class TrackedRevisionFileTest(unittest.TestCase):
    """The tracked revision is a plain file inside the repository, never a link or a path out."""

    def test_the_tracked_file_is_a_plain_repository_file(self):
        self.assertIsNone(tracked_file_problem(ROOT, ORACLE_REVISION_FILE))

    def test_outside_absolute_and_directory_paths_are_rejected(self):
        for rel in ("", "/etc/passwd", "../outside", "scripts/../scripts/cpu-oracle-revision", "scripts", "scripts/missing"):
            with self.subTest(path=rel):
                self.assertIsNotNone(tracked_file_problem(ROOT, rel))

    def test_a_symlink_that_leaves_the_repository_is_rejected(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch) / "repo"
            (root / "scripts").mkdir(parents=True)
            (root / "scripts" / "cpu-oracle-revision").write_text("a" * 40 + "\n", encoding="utf-8")
            self.assertIsNone(tracked_file_problem(root, "scripts/cpu-oracle-revision"))
            link = root / "scripts" / "linked-revision"
            link.symlink_to(Path(scratch) / "outside")
            (Path(scratch) / "outside").write_text("a" * 40 + "\n", encoding="utf-8")
            self.assertIn("outside the repository", tracked_file_problem(root, "scripts/linked-revision"))
            self.assertIsNone(tracked_file_problem(root, "scripts/cpu-oracle-revision"))


class ReadmeTest(unittest.TestCase):
    def test_readme_links_the_live_compatibility_report_and_gap_issues(self):
        readme = (ROOT / "README.md").read_text(encoding="utf-8")
        self.assertTrue(f"{REPO_URL}/issues/7" in readme, "README must link the compatibility report issue")
        self.assertTrue(f"{REPO_URL}/issues?q=label%3Agap" in readme, "README must link the issues labelled gap")
        self.assertNotRegex(readme, r"docs/COMPATIBILITY\.md|docs/COMPLETION_GAPS\.md")


class ExportKitWorkflowTest(unittest.TestCase):
    def setUp(self):
        self.text = (ROOT / ".github" / "workflows" / "export-kit.yml").read_text(encoding="utf-8")

    def test_a_src_push_to_main_runs_rendered_parity(self):
        on = top_level_block(self.text, "on")
        self.assertIn("  push:", on, "export-kit.yml must run on push")
        push = nested_block(on, "push", 2)
        branches = [m.group(1) for line in push if (m := re.fullmatch(r"\s*branches:\s*\[([^\]]*)\]\s*", line))]
        self.assertEqual(len(branches), 1, "export-kit.yml push must list its branches inline")
        self.assertIn("main", [branch.strip() for branch in branches[0].split(",")])
        paths = [m.group(1) for line in push if (m := re.fullmatch(r"\s*-\s*[\"']?([^\"']+)[\"']?\s*", line))]
        self.assertIn("src/**", paths, "a src/** push must trigger the rendered parity")

    def test_rendered_parity_compares_every_case_against_the_pinned_oracle(self):
        jobs = top_level_block(self.text, "jobs")
        parity = nested_block(jobs, "rendered-parity", 2)
        self.assertFalse(
            any(re.match(r"\s{4}if:", line) for line in parity),
            "rendered-parity must not be skipped on any trigger",
        )
        body = "\n".join(parity)
        self.assertRegex(body, ORACLE_PIN)
        self.assertRegex(body, ORACLE_READ)
        self.assertIn("scripts/parity.py", body)
        self.assertNotIn("--only", body, "the gate compares the whole catalog")

    def test_the_kit_dispatch_runs_only_after_parity_and_never_from_a_push(self):
        jobs = top_level_block(self.text, "jobs")
        dispatch = nested_block(jobs, "dispatch", 2)
        self.assertIn("    needs: rendered-parity", dispatch)
        condition = next(line for line in dispatch if re.match(r"\s{4}if:", line))
        self.assertIn("github.ref == 'refs/heads/main'", condition)
        self.assertIn("github.event_name != 'push'", condition)


class OracleRevisionTest(unittest.TestCase):
    """Every oracle checkout reads one tracked revision, so moving the oracle edits no workflow."""

    def test_the_tracked_file_holds_one_full_commit_sha(self):
        text = (ROOT / ORACLE_REVISION_FILE).read_text(encoding="utf-8")
        self.assertRegex(text, r"\A[0-9a-f]{40}\n\Z")

    def test_every_oracle_checkout_reads_the_tracked_file(self):
        expected = {
            "ci.yml": {"parity-windows", "catalog-smoke", "sweep"},
            "export-kit.yml": {"rendered-parity"},
        }
        for name, oracle_jobs in expected.items():
            with self.subTest(workflow=name):
                text = (ROOT / ".github" / "workflows" / name).read_text(encoding="utf-8")
                block = top_level_block(text, "jobs")
                names = [m.group(1) for line in block if (m := re.fullmatch(r"  ([\w-]+):", line))]
                found = set()
                for job in names:
                    body = "\n".join(nested_block(block, job, 2))
                    checkouts = body.count("repository: noisefactorllc/noisemaker-for-cpu")
                    if not checkouts:
                        continue
                    found.add(job)
                    self.assertEqual(len(re.findall(ORACLE_PIN, body)), checkouts, f"{name} job {job}")
                    self.assertRegex(body, ORACLE_READ, f"{name} job {job} does not read {ORACLE_REVISION_FILE}")
                self.assertEqual(found, oracle_jobs)


class WeeklySweepWorkflowTest(unittest.TestCase):
    """The bounded parameter sweep and stateful sequences gate the weekly CI.

    The test guards against accidental regressions: a deleted job, a widened
    trigger, a soft fail or a dropped argument. It does not pin the job's
    text, so a reviewed edit such as an action pin bump still passes.
    """

    def setUp(self):
        self.ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        jobs = top_level_block(self.ci, "jobs")
        self.assertIn("  sweep:", jobs, "ci.yml has no sweep job")
        self.job = nested_block(jobs, "sweep", 2)
        self.sweep = "\n".join(self.job)
        self.gate = [step for step in steps(self.job) if "scripts/parity.py" in step]

    def test_the_sweep_runs_only_on_schedule_or_dispatch(self):
        conditions = [line.strip() for line in self.job if line.startswith("    if:")]
        self.assertEqual(
            conditions,
            ["if: github.event_name == 'schedule' || github.event_name == 'workflow_dispatch'"],
            "the sweep runs only on the weekly schedule and on manual dispatch",
        )

    def test_nothing_in_the_sweep_soft_fails(self):
        self.assertNotIn("continue-on-error", self.sweep, "neither the job nor a step may soft-fail")
        self.assertEqual(len(self.gate), 1, "one step runs scripts/parity.py")
        self.assertNotRegex(self.gate[0], r"\|\|\s*true", "the sweep command must not ignore its exit status")

    def test_the_sweep_compares_against_the_same_pinned_oracle_as_the_parity_gate(self):
        export_kit = (ROOT / ".github" / "workflows" / "export-kit.yml").read_text(encoding="utf-8")
        gate = "\n".join(nested_block(top_level_block(export_kit, "jobs"), "rendered-parity", 2))
        for body in (self.sweep, gate):
            self.assertRegex(body, ORACLE_PIN)
            self.assertRegex(body, ORACLE_READ)

    def test_the_sweep_runs_every_case_with_the_sequence_example(self):
        self.assertIn("--example parity_sequence", self.sweep)
        for flag in ("--sweep", "--rust-sequence", "--json"):
            self.assertIn(flag, self.gate[0])
        self.assertNotIn("--only", self.gate[0], "the sweep covers the whole catalog")


if __name__ == "__main__":
    unittest.main()
