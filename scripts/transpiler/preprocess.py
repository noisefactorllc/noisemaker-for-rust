"""GLSL preprocessing + light normalization (pure Python).

Reproduces the parts of the reference JS pipeline (glsl-normalize.js + prepr)
that matter for the Python codegen:
  - strip `#version`
  - object-like `#define` expansion
  - `#ifdef`/`#ifndef`/`#if`/`#elif`/`#else`/`#endif`: static conditions are
    evaluated; conditions on a *runtime define* are lowered into real GLSL
    `if/else` fed by a uniform of that name
  - capture `out vec4 X;` -> global `vec4 X;` + record X in outputs
  - capture `in vecN Y;` varyings (dropped; codegen maps them to ctx.uv)

Unlike the JS normalizer we do NOT rewrite `uint`/`uvec`->`int`/`vec`: the Python
codegen handles unsigned types natively via the bit-exact uintmath runtime.
"""

from __future__ import annotations

import hashlib
from pathlib import Path
import re
import struct

_IDENT = re.compile(r"\b[A-Za-z_]\w*\b")
_DEFINE = re.compile(r"define\s+(\w+)(?:\(|\s|$)")
_SHARED_DIR = Path(__file__).resolve().parents[2] / "shaders" / "shared"
_INCLUDE_DIGEST_DOMAIN = b"nm-include-v1\x00"


def _strip_comments(source: str) -> str:
    """Remove block and line comments before preprocessing. The tokenizer strips
    comments too, but the preprocessor runs first on raw text — a `//` comment
    trailing a `#define` value (e.g. `#define MAX_PAIRS 32  // ...`) would
    otherwise be captured into the macro and comment out every later expansion.
    GLSL has no string literals, so this is unambiguous."""
    source = re.sub(r"/\*.*?\*/", " ", source, flags=re.DOTALL)
    # Shader sources read a bare CR as a line break, so a `//` run ends at CR or LF.
    source = re.sub(r"//[^\r\n]*", "", source)
    return source


def _normalize_lone_cr(source: str) -> str:
    """Read a lone CR as a line break so CR-only shader sources split into the
    same lines as LF. CRLF is untouched (byte-for-byte line-ending
    preservation holds); only lone CRs are rewritten, and they become LF."""
    return re.sub(r"\r(?!\n)", "\n", source)


# filter/chrome funnels the smoothness slider through `smoothness / 100.0` in
# both blur orientations (chBlurH / chBlurV). Relaxed-math backends lower that
# division to an approximate reciprocal multiply, so the canonical source is
# rewritten to an explicit f32 reciprocal.
#
# The quotient is located by scanning tokens, not by one regex: a single
# pattern cannot balance the parentheses a shader is free to add (`(smoothness)
# / (100.0)` is the same quotient) nor tell code from a comment. The scanner
# runs over a comment mask that is exactly as long as the source, so a quotient
# inside a comment is never read as code — an earlier version rewrote one and
# raised on `smoothness/1e2` in another. Passthrough is the normal outcome for
# a source with no such quotient; the only hard failure is a comment *inside*
# the quotient itself, where dropping it would silently edit the shader.
_CHROME_RECIPROCAL_CAST = "float(smoothness) * float(1.0 / 100.0)"
# `chMap` shares the effect but declares no smoothness uniform, so the rewrite
# is gated on the declaration and leaves chMap byte-for-byte alone. The gate
# reads a whole `uniform ...;` statement, so a precision qualifier
# (`highp float`) or a multi-declarator list (`float smoothness, k;`) still
# counts — an exact-spelling regex over the declaration missed both, which is
# the same silent-divergence class the token scan exists to close.
_CHROME_UNIFORM = re.compile(r"\buniform\b([^;]*);")
_CHROME_SMOOTHNESS = re.compile(r"(?<![\w.])smoothness\b")
_CHROME_NUMBER = re.compile(r"(?:\d+\.\d*|\.\d+|\d+)(?:[eE][+-]?\d+)?[fF]?")
_BLANK = " \t\r\n"
_FLOAT_EXPONENT = re.compile(r"[eE]")


def _chrome_mask_comments(source: str) -> str:
    """Blank every comment with spaces, one space per source character.

    Unlike `_strip_comments_preserving_lines` this keeps the text exactly as
    long as the input, so an offset found in the mask addresses the same
    character of the original. That is what lets the rewrite read code while
    leaving the source — comments included — byte-identical everywhere else.
    """
    out: list[str] = []
    index = 0
    total = len(source)
    while index < total:
        char = source[index]
        following = source[index + 1] if index + 1 < total else ""
        if char == "/" and following == "/":
            while index < total and source[index] not in "\r\n":
                out.append(" ")
                index += 1
            continue
        if char == "/" and following == "*":
            out.append("  ")
            index += 2
            while index < total:
                if source[index] == "*" and index + 1 < total and source[index + 1] == "/":
                    out.append("  ")
                    index += 2
                    break
                out.append("\n" if source[index] == "\n" else " ")
                index += 1
            continue
        out.append(char)
        index += 1
    return "".join(out)


def _chrome_is_hundred(literal: str) -> bool:
    """True when a GLSL float literal is exactly one hundred.

    Every spelling of the same quotient counts: `100`, `100.`, `100.0`,
    `100.0f`, `1e2`. A longer literal is a different operand — `100.5` and
    `1000.0` divide by something else, so they are not this correction.
    """
    text = literal.rstrip("fF")
    if _FLOAT_EXPONENT.search(text):
        return float(text) == 100.0
    whole, _, fraction = text.partition(".")
    return not fraction.strip("0") and int(whole or "0") == 100


def _chrome_declares_smoothness(code: str) -> bool:
    """True when a `uniform` statement declares the `smoothness` float.

    The declarator list is scanned rather than spelled out, so
    `uniform highp float smoothness;` and `uniform float k, smoothness;` both
    count. A `smoothness` that only appears in an expression, or one declared
    as another type, does not: the quotient `float(smoothness)` rewrite only
    makes sense for the float uniform the chrome blur pass uses.
    """
    for statement in _CHROME_UNIFORM.finditer(code):
        words = {match.group(0) for match in _IDENT.finditer(statement.group(1))}
        if "smoothness" in words and "float" in words:
            return True
    return False


def _chrome_matching_paren(code: str, open_pos: int) -> int | None:
    """Offset of the `)` that closes the `(` at `open_pos`, or None."""
    depth = 0
    for index in range(open_pos, len(code)):
        char = code[index]
        if char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
            if depth == 0:
                return index
    return None


def _chrome_group_wrapper(code: str, word_start: int, end: int) -> tuple[int, int] | None:
    """(`start`, `end`) of a parenthesised group holding exactly this quotient.

    `2.0 * (smoothness / 100.0)` divides by a hundred just as
    `2.0 * smoothness / 100.0` does, so the enclosing group is part of the
    quotient, not a call or index around it. Only a `(` whose matching `)`
    lands directly after the divisor counts; anything with more inside is a
    compound expression and is left alone. The parens themselves are kept, so
    operator precedence around the rewritten product is unchanged.
    """
    found: tuple[int, int] | None = None
    cursor = word_start - 1
    while True:
        while cursor >= 0 and code[cursor] in _BLANK:
            cursor -= 1
        if cursor < 0 or code[cursor] != "(":
            return found
        close = _chrome_matching_paren(code, cursor)
        if close is None or any(code[at] not in _BLANK for at in range(end, close)):
            return found
        # `sqrt(smoothness / 100.0)` is a call argument, not a quotient group.
        # A wrapper only ever sits after an operator, a `,` or `(`, so an
        # identifier in front of the paren means a call and stops the fold.
        before = cursor - 1
        while before >= 0 and code[before] in _BLANK:
            before -= 1
        if before >= 0 and (code[before].isalnum() or code[before] == "_"):
            return found
        found = (cursor, close + 1)
        end = close + 1
        cursor -= 1


def _chrome_operand_left(code: str, word_start: int, slash: int) -> int | None:
    """Start offset of the dividend `smoothness`, with any wrapping parens.

    The closing parens of `(smoothness)` sit between the word and the slash,
    and the opening ones before the word, so both sides are folded. Returns
    None when the dividend is not the bare uniform — `float(smoothness)`
    already carries the f32 cast this rewrite would add, and `u.smoothness` is
    a different value.
    """
    index = word_start + len("smoothness")
    while index < slash and code[index] in _BLANK:
        index += 1
    closes = 0
    while index < slash and code[index] == ")":
        closes += 1
        index += 1
        while index < slash and code[index] in _BLANK:
            index += 1
    if index != slash:
        return None  # something other than blanks and parens follows the word
    begin = word_start
    for _ in range(closes):
        cursor = begin - 1
        while cursor >= 0 and code[cursor] in _BLANK:
            cursor -= 1
        if cursor < 0 or code[cursor] != "(":
            return None  # unbalanced: not a wrapper around this word
        begin = cursor
    if begin >= 1 and (code[begin - 1].isalnum() or code[begin - 1] in "_"):
        return None  # an enclosing call or index, e.g. `float(smoothness)`
    return begin


def _chrome_is_cast_dividend(code: str, word_start: int) -> bool:
    """True when the word is the argument of a `float(...)` cast.

    That quotient already divides an f32, so it needs no rewrite; it is skipped
    rather than reported as something the scanner failed to understand.
    """
    cursor = word_start - 1
    while cursor >= 0 and code[cursor] in _BLANK:
        cursor -= 1
    if cursor < 1 or code[cursor] != "(":
        return False
    cursor -= 1
    while cursor >= 0 and code[cursor] in _BLANK:
        cursor -= 1
    end = cursor + 1
    while cursor >= 0 and (code[cursor].isalnum() or code[cursor] == "_"):
        cursor -= 1
    return code[cursor + 1 : end] == "float"


def _chrome_operand_right(code: str, start: int) -> tuple[int, str] | None:
    """(`end`, literal text) of the divisor operand at `start`.

    Parentheses around a plain literal fold away, so `( 100.0 )` reads as the
    same operand. A compound divisor (`(a * 100.0)`) returns None: it is not a
    division by a literal and is left alone.
    """
    index = start
    opens = 0
    while index < len(code) and code[index] in _BLANK:
        index += 1
    while index < len(code) and code[index] == "(":
        opens += 1
        index += 1
        while index < len(code) and code[index] in _BLANK:
            index += 1
    number = _CHROME_NUMBER.match(code, index)
    if number is None:
        return None
    end = number.end()
    for _ in range(opens):
        cursor = end
        while cursor < len(code) and code[cursor] in _BLANK:
            cursor += 1
        if cursor >= len(code) or code[cursor] != ")":
            return None
        end = cursor + 1
    return end, number.group(0)


def _adapt_chrome_reciprocal(source: str, effect_id: str | None) -> str:
    """Rewrite the smoothness-by-a-hundred quotients of the chrome blur pass."""
    if not _CHROME_SMOOTHNESS.search(source):
        return source
    code = _chrome_mask_comments(source)
    assert len(code) == len(source), "comment mask must keep every offset"
    if not _chrome_declares_smoothness(code):
        return source
    pieces: list[str] = []
    cursor = 0
    for match in _CHROME_SMOOTHNESS.finditer(code):
        # Closing parens of a `(smoothness)` wrapper sit between the word and
        # the slash; `_chrome_operand_left` then checks they really wrap it.
        slash = match.end()
        while slash < len(code) and (code[slash] in _BLANK or code[slash] == ")"):
            slash += 1
        if slash >= len(code) or code[slash] != "/":
            continue  # a use of the uniform, not a division by anything
        divisor = _chrome_operand_right(code, slash + 1)
        if divisor is None or not _chrome_is_hundred(divisor[1]):
            continue  # divides by something other than a hundred
        if _chrome_is_cast_dividend(code, match.start()):
            continue  # already an f32 division: nothing to add
        begin = _chrome_operand_left(code, match.start(), slash)
        if begin is None:
            continue  # wrapped in a call or index: not this quotient
        core_begin, core_end = begin, divisor[0]
        lead = trail = ""
        wrapper = _chrome_group_wrapper(code, core_begin, core_end)
        if wrapper is not None:
            # A group around the whole quotient is kept verbatim: replacing
            # `x / (smoothness / 100.0)` with `x / float(smoothness) * ...`
            # would rebind the division. `lead`/`trail` copy the group's own
            # parens (and any blank/paren run before the dividend) straight
            # from the source, so the group survives the rewrite. Slicing them
            # as `source[begin:wrapper[0]]` would be empty whenever a `(`
            # opens exactly at the dividend, which dropped the opening paren
            # and left `2.0 * (smoothness / 100.0)` with an unbalanced `)`.
            lead, trail = source[wrapper[0]:core_begin], source[core_end:wrapper[1]]
            begin, end = wrapper[0], wrapper[1]
        else:
            begin, end = core_begin, core_end
        raw = source[core_begin:core_end]
        whole = lead + raw + trail
        if "//" in whole or "/*" in whole:
            # The mask read code across a comment, so this quotient is not one
            # contiguous expression. Refuse rather than silently dropping the
            # comment while rewriting the surrounding text.
            raise ValueError(
                f"{effect_id}: comment inside the smoothness-by-a-hundred "
                f"quotient at offset {begin}; cannot rewrite it safely"
            )
        pieces.append(source[cursor:begin])
        # Keep the line count and the line-ending style: a quotient split over
        # two lines stays two lines, and CRLF stays CRLF, so the adapted source
        # diffs as one statement rather than a line join. The `lead`/`trail`
        # slices already carry any line break outside the quotient core, so
        # only the breaks *inside* it need re-emitting.
        newlines = "".join(ch for ch in raw if ch in "\r\n")
        pieces.append(lead + _CHROME_RECIPROCAL_CAST + newlines + trail)
        cursor = end
    # No quotient to adapt is the normal outcome for a source that does not
    # use this pattern (chMap shares the effect), so passthrough, never a
    # build failure. An earlier version raised here and broke every other
    # snippet in the same effect.
    pieces.append(source[cursor:])
    return "".join(pieces)


def _adapt_canonical_source(source: str, effect_id: str | None) -> str:
    def replace_once(before, after):
        nonlocal source
        if before not in source:
            raise ValueError(f"{effect_id}: canonical source changed: {before.splitlines()[0]}")
        source = source.replace(before, after, 1)

    if effect_id == "synth/noise" and "float simplexRaw(" in source:
        # The Metal octave shares the rounded base coordinate across channels.
        replace_once("float simplexRaw(vec2 st, vec2 freq, float s) {",
                     "float simplexRawWithUvX(vec2 st, vec2 freq, float uvX) {")
        replace_once("    vec2 uv = st * freq;\n    uv.x += s;",
                     "    vec2 uv = vec2(uvX, float(st.y * freq.y));")
        replace_once("vec2 x0 = uv - i + dot(i, C.xx);",
                     "vec2 x0 = vec2(float(uv.x - i.x), float(uv.y - i.y)) + dot(i, C.xx);")
        signature = "float simplexValue(vec2 st, vec2 freq, float s, float blend) {"
        replace_once(signature, """float simplexRaw(vec2 st, vec2 freq, float s) {
    return simplexRawWithUvX(st, freq, float(float(st.x * freq.x) + s));
}
float simplexValueWithUvX(vec2 st, vec2 freq, float uvX, float blend) {
    return periodicFunction(map(simplexRawWithUvX(st, freq, uvX), -1.0, 1.0, 0.0, 1.0) - blend);
}
""" + signature)
        replace_once("cos(p * TAU)", "cos(float(p * 6.28318530718))")
        replace_once("""        vec3 layer = vec3(
            simplexRaw(st, baseFreq, octSeed),
            simplexRaw(st, baseFreq, octSeed + 10.0),
            simplexRaw(st, baseFreq, octSeed + 20.0)
        );""", """        float baseX = float(float(st.x * baseFreq.x) + octSeed);
        vec3 layer = vec3(
            simplexRawWithUvX(st, baseFreq, baseX),
            simplexRawWithUvX(st, baseFreq, float(baseX + 10.0)),
            simplexRawWithUvX(st, baseFreq, float(baseX + 20.0))
        );""")
        replace_once("    color.r = value(st, freq, s, blend);", """    if (NOISE_TYPE == 10) {
        float baseX = float(float(st.x * freq.x) + s);
        color.r = simplexValueWithUvX(st, freq, baseX, blend);
        color.g = simplexValueWithUvX(st, freq, float(baseX + 10.0), blend);
        color.b = simplexValueWithUvX(st, freq, float(baseX + 20.0), blend);
        return color;
    }
    color.r = value(st, freq, s, blend);""")
        replace_once("float base = map(75.0, 1.0, 100.0, 40.0, 1.0);", "float base = 10.84848403930664;")
        replace_once("float base = map(75.0, 1.0, 100.0, 6.0, 0.5);", "float base = 1.8888888359069824;")
        replace_once("float base = map(75.0, 1.0, 100.0, 20.0, 3.0);", "float base = 7.292929649353027;")
    elif effect_id == "points/physical" and "float noise2D(" in source:
        # The wandering lattice saturates negative coordinates on conversion.
        lattice = "uint n = uint(i.x) + uint(i.y) * 57u;"
        replace_once(lattice, "i = max(i, vec2(0.0));\n    " + lattice)
    elif effect_id == "synth3d/noise3d":
        replace_once("float hash4(vec4 p) {\n    vec4 ps = p + float(seed) * 0.1;",
                     "float hash4(vec4 p, vec4 k) {\n"
                     "    float cpuSeedOffset = float(seed * 0.1);\n"
                     "    vec4 cpuLatticeOffset = k + cpuSeedOffset;\n"
                     "    vec4 ps = p + cpuLatticeOffset;")
        replace_once("vec4 grad4(vec4 p) {\n    float h1 = hash4(p);\n    float h2 = hash4(p + 127.1);\n    float h3 = hash4(p + 269.5);\n    float h4 = hash4(p + 419.2);",
                     "vec4 grad4(vec4 p, vec4 k) {\n    float h1 = hash4(p, k);\n    float h2 = hash4(p, k + 127.1);\n    float h3 = hash4(p, k + 269.5);\n    float h4 = hash4(p, k + 419.2);")
        source, count = re.subn(r"grad4\(vec4\(i\.xyz, (iw[01])\) \+ (vec4\([01],[01],[01],0\))\)", r"grad4(vec4(i.xyz, \1), \2)", source)
        if count != 16:
            raise ValueError(f"{effect_id}: expected 16 lattice corners, found {count}")
    elif effect_id == "synth3d/cell3d":
        replace_once("vec3 hash3(vec3 p) {\n    p = p + float(seed) * 0.1;",
                     "vec3 hash3(vec3 base, vec3 neighbor) {\n"
                     "    float cpuSeedOffset = float(seed * 0.1);\n"
                     "    vec3 cpuCellPos = base + neighbor;\n"
                     "    vec3 p = vec3(base.x + float(neighbor.x + cpuSeedOffset), cpuCellPos.y + cpuSeedOffset, cpuCellPos.z + cpuSeedOffset);")
        replace_once("vec3 randomOffset = hash3(cellPos);", "vec3 randomOffset = hash3(i, neighbor);")
    elif effect_id == "synth/perlin":
        replace_once("float hash3(vec3 p) {\n    // Add seed to input to vary the noise pattern\n    p = p + float(seed) * 0.1;",
                     "float hash3(vec3 p, vec3 k) {\n"
                     "    float cpuSeedOffset = float(seed * 0.1);\n"
                     "    vec2 cpuLatticeOffset = k.xy + cpuSeedOffset;\n"
                     "    p = vec3(p.x + cpuLatticeOffset.x, p.y + cpuLatticeOffset.y, float(p.z + cpuSeedOffset) + k.z);")
        replace_once("vec3 grad3(vec3 p) {\n    // Generate 3 independent random values\n    float h1 = hash3(p);\n    float h2 = hash3(p + 127.1);\n    float h3 = hash3(p + 269.5);",
                     "vec3 grad3(vec3 p, vec3 k) {\n    float h1 = hash3(p, k);\n    float h2 = hash3(p, k + 127.1);\n    float h3 = hash3(p, k + 269.5);")
        source, count = re.subn(r"grad3\(vec3\(i\.xy, (iz[01])\) \+ (vec3\([01],[01],0\))\)", r"grad3(vec3(i.xy, \1), \2)", source)
        if count != 8:
            raise ValueError(f"{effect_id}: expected 8 lattice corners, found {count}")
    elif effect_id in {"synth3d/reactionDiffusion3d", "synth3d/cellularAutomata3d"}:
        replace_once("float hash3(vec3 p) {\n    p = p + float(seed) * 0.1;\n    p = fract(p * vec3(0.1031, 0.1030, 0.0973));\n    p += dot(p, p.yxz + 33.33);\n    return fract((p.x + p.y) * p.z);\n}",
                     "float hash3(vec3 p) {\n    p = p + float(seed * 0.1);\n    p = fract(p * vec3(0.1031, 0.1030, 0.0973));\n    float cpuHashDot = dot(p, p.yxz + 33.33);\n    return fract(float(float(float(p.x + p.y) + float(cpuHashDot + cpuHashDot)) * float(p.z + cpuHashDot)));\n}")

    source = re.sub(r"\bmod\(\s*([A-Za-z_]\w*(?:\.[xyzw]{1,4})?)\s*\+\s*1\.0\s*,\s*2\.0\s*\)\s*-\s*1\.0\b", r"(\1 - 2.0 * floor((\1 + 1.0) * 0.5))", source)
    source = source.replace("return fract((p3.x + p3.y) * p3.z);", "return fract(float(float(p3.x + p3.y) * p3.z));")
    source = source.replace("return fract((p3.xx + p3.yz) * p3.zy);", "return fract(vec2(float(float(p3.x + p3.y) * p3.z), float(float(p3.x + p3.z) * p3.y)));")
    if effect_id == "filter/chrome":
        # Both chrome blur orientations (chBlurH / chBlurV) share this
        # statement; the rewrite itself gates on the smoothness uniform, so
        # chMap (no such uniform) is returned untouched.
        source = _adapt_chrome_reciprocal(source, effect_id)
    if effect_id == "filter/extrude":
        replace_once("float s = 1.0 + h * (depth / 100.0) * 0.4;", "float s = float(1.0 + h * (depth / 100.0) * 0.4);")
        replace_once("bool topHit = all(lessThanEqual(abs(P - faceCenter), faceHalf));", "bool topHit = all(lessThanEqual(abs((P - imgCenter) - (cellC - imgCenter) * s), faceHalf));")
    if effect_id == "filter/scatter" and "vec2 rnd = hash22(" in source:
        replace_once("hash22(hashCoord + float(seed) * 101.7)", "hash22(hashCoord + float(seed * 101.7))")
    if effect_id == "synth/navierStokes" and "float hash11(float x) {" in source:
        replace_once("return fract(sin(x * 12.9898) * 43758.5453);", "return fract(float(float(sin(float(float(x) * 12.9898))) * 43758.5453));")
    return source


# A UTF-8 BOM (`\ufeff`) is not matched by `\s`, yet it legally prefixes a shader
# source or an include body. Both directive guards therefore tolerate any mix of
# leading whitespace and BOMs before the `#`: otherwise `\ufeff#include "..."`
# (or `  \ufeff#include "..."`) is not seen as a directive at all — it is emitted
# verbatim, and a BOM-glued `#version` in a dependency slips past the ban.
_LEADING_BLANK = r"[\s\ufeff]*"
_INCLUDE_DIRECTIVE = re.compile(r"^" + _LEADING_BLANK + r"#\s*include\b")
_VALID_INCLUDE = re.compile(r'[ \t]*#include[ \t]+"(shared/[A-Za-z0-9_.-]+\.glsl)"[ \t]*')
_VERSION_DIRECTIVE = re.compile(r"^" + _LEADING_BLANK + r"#\s*version\b", re.MULTILINE)


def _load_shared_include(inc_name: str) -> str | None:
    if not inc_name.startswith("shared/"):
        return None
    rel = inc_name[len("shared/"):]
    if not rel or "/" in rel or "\\" in rel or ".." in rel:
        return None
    candidate = _SHARED_DIR / rel
    if candidate.is_file():
        return candidate.read_bytes().decode("utf-8")
    return None


def _resolve_include_text(inc_name: str, includes=None) -> str | None:
    if callable(includes):
        return includes(inc_name)
    if isinstance(includes, dict):
        if inc_name in includes:
            return includes[inc_name]
        return _load_shared_include(inc_name)
    if includes is None:
        return _load_shared_include(inc_name)
    return None


def _strip_comments_preserving_lines(source: str) -> str:
    """Replace block and line comments with spaces while preserving newlines."""
    out: list[str] = []
    i = 0
    n = len(source)
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and source[i] not in "\r\n":
                out.append(" ")
                i += 1
            continue
        if ch == "/" and nxt == "*":
            out.append(" ")
            out.append(" ")
            i += 2
            while i < n:
                if source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    out.append(" ")
                    out.append(" ")
                    i += 2
                    break
                out.append("\n" if source[i] == "\n" else " ")
                i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _expand_includes_with_resolved(
    source: str,
    includes=None,
    stack: tuple[str, ...] = (),
    seen: set[str] | None = None,
    resolved_map: dict[str, str] | None = None,
) -> tuple[str, dict[str, str]]:
    if seen is None:
        seen = set()
    if resolved_map is None:
        resolved_map = {}
    # A lone CR is a line break in GLSL/WGSL source; read it as one so CR-only
    # stages split and mask into the same lines as LF. CRLF is unchanged.
    source = _normalize_lone_cr(source)
    masked_lines = _strip_comments_preserving_lines(source).split("\n")
    raw_lines = source.split("\n")
    out: list[str] = []
    for index, (raw, masked) in enumerate(zip(raw_lines, masked_lines, strict=True)):
        eol = "\n" if index < len(raw_lines) - 1 else ""
        # The guard (like `_VERSION_DIRECTIVE`) tolerates whitespace and BOMs
        # mixed before the `#`, so any such line is routed into the fail-closed
        # raw-line validation below instead of being emitted verbatim.
        if not _INCLUDE_DIRECTIVE.match(masked):
            out.append(raw + eol)
            continue
        # Validate against the raw line (so trailing // or /* comments on #include fail closed).
        if eol and raw.endswith("\r"):
            raw = raw[:-1]
            eol = "\r\n"
        directive = _VALID_INCLUDE.fullmatch(raw)
        if not directive or ".." in directive.group(1):
            raise ValueError(f"Invalid #include directive: {raw.strip()}")
        inc_name = directive.group(1)
        if inc_name in stack:
            cycle = " -> ".join([*stack, inc_name])
            raise ValueError(f"Cyclic #include detected: {cycle}")
        if inc_name in seen:
            raise ValueError(f"duplicate-include: {inc_name} included more than once")
        resolved = _resolve_include_text(inc_name, includes)
        if resolved is None:
            raise FileNotFoundError(f"Missing #include target: {inc_name}")
        if _VERSION_DIRECTIVE.search(
            _strip_comments_preserving_lines(_normalize_lone_cr(resolved))
        ):
            raise ValueError(f"Included shader {inc_name} must not contain a #version directive")
        seen.add(inc_name)
        resolved_map[inc_name] = resolved
        expanded, _ = _expand_includes_with_resolved(
            resolved, includes, (*stack, inc_name), seen, resolved_map
        )
        if expanded.endswith("\n"):
            out.append(expanded)
        else:
            out.append(expanded + eol)
    return "".join(out), resolved_map


def _expand_includes(
    source: str,
    includes=None,
    stack: tuple[str, ...] = (),
    seen: set[str] | None = None,
) -> str:
    expanded, _ = _expand_includes_with_resolved(source, includes, stack, seen)
    return expanded


def _u64be_frame(data: bytes) -> bytes:
    return struct.pack(">Q", len(data)) + data


def compute_include_digest(stage_path: str, entry_source: str, deps: dict[str, str]) -> str:
    """Compute canonical nm-include-v1 SHA-256 with u64be length framing."""
    h = hashlib.sha256()
    h.update(_INCLUDE_DIGEST_DOMAIN)
    h.update(_u64be_frame(stage_path.encode("utf-8")))
    h.update(_u64be_frame(entry_source.encode("utf-8")))
    for dep_path_bytes, dep_path in sorted((p.encode("utf-8"), p) for p in deps):
        h.update(_u64be_frame(dep_path_bytes))
        h.update(_u64be_frame(deps[dep_path].encode("utf-8")))
    return h.hexdigest()


def compute_shader_digest(source: str, includes=None, *, stage_path: str = "glsl/main.glsl") -> str:
    """Compute shader source digest; canonical nm-include-v1 when #include directives are present."""
    _, resolved_map = _expand_includes_with_resolved(source, includes)
    if not resolved_map:
        return hashlib.sha256(source.strip().encode("utf-8")).hexdigest()
    return compute_include_digest(stage_path, source, resolved_map)


def normalize(
    source: str,
    runtime_defines: dict | None = None,
    *,
    effect_id: str | None = None,
    includes=None,
    adapt_canonical: bool = True,
) -> dict:
    runtime_defines = runtime_defines or {}
    # Lone CR is a line break in shader source; normalize so every stage splits
    # into the same lines as LF. CRLF is untouched.
    source = _normalize_lone_cr(source)
    if adapt_canonical:
        source = _adapt_canonical_source(source, effect_id)
    expanded = _expand_includes(source, includes)
    stripped = _strip_comments(expanded)
    body = _preprocess(stripped, runtime_defines)

    out_lines = []
    outputs = []
    varyings = []
    varying_types = {}
    for line in body.split("\n"):
        m = re.match(r"\s*(?:layout\s*\([^)]*\)\s*)?out\s+(\w+)\s+(\w+)\s*;\s*$", line)
        if m:
            outputs.append(m.group(2))
            out_lines.append(f"{m.group(1)} {m.group(2)};")
            continue
        m = re.match(r"\s*(?:flat\s+)?in\s+(\w+)\s+(\w+)\s*;\s*$", line)
        if m:
            varyings.append(m.group(2))
            varying_types[m.group(2)] = m.group(1)
            continue  # codegen maps varyings to ctx.uv
        out_lines.append(line)

    # Declare runtime-define uniforms (they were lowered to runtime branches).
    decls = "".join(f"uniform {'float' if t == 'float' else 'int'} {name};\n" for name, t in runtime_defines.items())
    return {
        "source": decls + "\n".join(out_lines),
        "outputs": outputs or ["fragColor"],
        "varyings": varyings,
        "varyingTypes": varying_types,
    }


def _preprocess(source: str, runtime_defines: dict) -> list:
    out = []
    defines: dict[str, str] = {}
    stack = []  # frames: {"kind": "static"|"runtime"|"include_all", "active", "taken", "outer"}
    depth = [0]  # brace nesting of emitted content; list for closure mutation

    def emitting():
        return all(f["active"] for f in stack)

    def emit(line):
        out.append(line)
        depth[0] += line.count("{") - line.count("}")

    for raw in source.split("\n"):
        s = raw.strip()
        if s.startswith("#"):
            d = s[1:].strip()
            head = d.split()[0] if d else ""
            if head == "version" or head in ("extension", "pragma", "line"):
                continue
            if head == "define":
                if emitting() and not re.match(r"define\s+\w+\(", d):  # object-like only
                    m = re.match(r"define\s+(\w+)(?:\s+(.*))?$", d)
                    if m:
                        defines[m.group(1)] = (m.group(2) or "").strip()
                continue
            if head == "undef":
                if emitting():
                    defines.pop(d.split()[1], None)
                continue
            if head in ("ifdef", "ifndef", "if"):
                outer = emitting()
                if outer and _cond_runtime(d, head, runtime_defines):
                    if depth[0] == 0:
                        # A runtime #if at global scope gates whole declarations
                        # (e.g. conditionally-compiled functions), which can't be
                        # a runtime `if`. Include ALL branches — the transpiled
                        # functions are uniquely named and dispatched at runtime
                        # by a separate statement-scope #if.
                        stack.append({"kind": "include_all", "active": True, "taken": True, "outer": outer})
                    else:
                        emit(f"if ({_glsl_cond(d, head, defines)}) {{ __nm_preprocessor_branch__;")
                        stack.append({"kind": "runtime", "active": True, "taken": True, "outer": outer})
                else:
                    val = _eval(d, head, defines, runtime_defines) if outer else False
                    stack.append({"kind": "static", "active": outer and val, "taken": val, "outer": outer})
                continue
            if head == "elif":
                fr = stack[-1]
                if fr["kind"] == "include_all":
                    pass  # every branch is emitted
                elif fr["kind"] == "runtime":
                    emit(f"}} else if ({_glsl_cond(d, 'if', defines)}) {{ __nm_preprocessor_branch__;")
                    fr["active"] = True
                else:
                    if fr["taken"]:
                        fr["active"] = False
                    else:
                        val = _eval(d, "if", defines, runtime_defines) if fr["outer"] else False
                        fr["active"] = fr["outer"] and val
                        fr["taken"] = fr["taken"] or val
                continue
            if head == "else":
                fr = stack[-1]
                if fr["kind"] == "include_all":
                    pass
                elif fr["kind"] == "runtime":
                    emit("} else { __nm_preprocessor_branch__;")
                    fr["active"] = True
                else:
                    fr["active"] = fr["outer"] and (not fr["taken"])
                    fr["taken"] = True
                continue
            if head == "endif":
                fr = stack.pop()
                if fr["kind"] == "runtime":
                    emit("}")
                continue
            continue  # unknown directive
        if emitting():
            emit(_expand(raw, defines))
    return "\n".join(out)


def _expand(line: str, defines: dict) -> str:
    if not defines:
        return line
    for _ in range(16):
        changed = False

        def repl(m):
            nonlocal changed
            name = m.group(0)
            if name in defines:
                changed = True
                return defines[name]
            return name

        new = _IDENT.sub(repl, line)
        line = new
        if not changed:
            break
    return line


def _cond_runtime(directive: str, head: str, runtime_defines: dict) -> bool:
    # #ifdef/#ifndef are about DEFINEDNESS: a runtime define is always "defined"
    # (bound as a uniform), so those resolve statically. Only `#if <expr on the
    # value>` needs runtime lowering.
    if not runtime_defines or head in ("ifdef", "ifndef"):
        return False
    return any(rd in set(_IDENT.findall(directive)) for rd in runtime_defines)


def _strip_kw(directive: str) -> str:
    return re.sub(r"^(elif|ifdef|ifndef|if)\b\s*", "", directive).strip()


def _glsl_cond(directive: str, head: str, defines: dict) -> str:
    if head == "ifdef":
        return "true"
    if head == "ifndef":
        return "false"
    return _expand(_strip_kw(directive), defines)


def _eval(directive: str, head: str, defines: dict, runtime_defines: dict | None = None) -> bool:
    runtime_defines = runtime_defines or {}
    if head == "ifdef":
        n = directive.split()[1]
        return n in defines or n in runtime_defines
    if head == "ifndef":
        n = directive.split()[1]
        return n not in defines and n not in runtime_defines
    expr = _strip_kw(directive)
    expr = re.sub(r"defined\s*\(\s*(\w+)\s*\)", lambda m: "1" if m.group(1) in defines else "0", expr)
    expr = re.sub(r"defined\s+(\w+)", lambda m: "1" if m.group(1) in defines else "0", expr)
    expr = _expand(expr, defines)
    # undefined identifiers evaluate to 0 in C/GLSL #if
    expr = _IDENT.sub(lambda m: m.group(0) if m.group(0) in ("true", "false") else "0", expr)
    py = (
        expr.replace("&&", " and ")
        .replace("||", " or ")
        .replace("!", " not ")
        .replace(" not =", " !=")
        .replace("true", "1")
        .replace("false", "0")
    )
    py = re.sub(r"(?<![<>=!])=(?!=)", "==", py)  # stray single = (rare) -> ==
    try:
        return bool(eval(py, {"__builtins__": {}}, {}))
    except Exception:
        return False
