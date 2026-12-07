#!/usr/bin/env python3
"""Build or verify the immutable content-addressed legacy 1.x shader editions.

Extracts pinned 1.x release trees from a noisemaker reference checkout,
transpiles their GLSL passes directly into structural typed IR without applying
rolling-bundle canonical adaptations, and writes deduplicated JSON artifacts
under src/legacy_1x/.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
if str(REPOSITORY_ROOT) not in sys.path:
    sys.path.insert(0, str(REPOSITORY_ROOT))

from scripts.transpiler.typed_ir import emit_typed_ir

OUT_DIR = REPOSITORY_ROOT / "src" / "legacy_1x"

EDITIONS = [
    {
        "version": "1.5.48",
        "tag": "v1.5.48",
        "revision": "8fe30fe6729f520fbb06951d0df7c2b86c2583c2",
    },
    {
        "version": "1.0.359",
        "tag": "v1.0.359",
        "revision": "bd38cd7f91caab0914711022da72b24526640a16",
    },
    {
        "version": "1.0.353",
        "tag": "v1.0.353",
        "revision": "7c1ec2270057f89981b336aebad505fad351bc63",
    },
]

LINE_MAP = {
    "1": "1.5.48",
    "1.5": "1.5.48",
    "1.5.48": "1.5.48",
    "1.0": "1.0.359",
    "1.0.359": "1.0.359",
    "1.0.353": "1.0.353",
}

ITERATED_IDS = frozenset(
    {
        "filter/convolutionFeedback",
        "filter/feedback",
        "filter/motionBlur",
        "filter/temporalAberration",
        "filter3d/flow3d",
        "points/attractor",
        "points/buddhabrot",
        "points/dla",
        "points/flock",
        "points/flow",
        "points/hydraulic",
        "points/lenia",
        "points/life",
        "points/physarum",
        "points/physical",
        "render/loopBegin",
        "render/pointsBillboardRender",
        "render/pointsEmit",
        "render/pointsRender",
        "synth/cellularAutomata",
        "synth/mnca",
        "synth/navierStokes",
        "synth/reactionDiffusion",
        "synth3d/cellularAutomata3d",
        "synth3d/reactionDiffusion3d",
    }
)

RENDER_ALLOWLIST = frozenset(
    {
        "render/loopBegin",
        "render/loopEnd",
        "render/meshLoader",
        "render/meshRender",
        "render/pointsBillboardRender",
        "render/pointsEmit",
        "render/pointsRender",
        "render/render3d",
        "render/renderCubemap3d",
        "render/renderCubemapSurface",
        "render/renderLandscape3d",
        "render/renderLit3d",
    }
)

EXTRACT_SCRIPT = r"""
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

const root = process.argv[1]
const effectsRoot = path.join(root, 'shaders', 'effects')
const namespaces = fs.readdirSync(effectsRoot, { withFileTypes: true })
  .filter((d) => d.isDirectory())
  .map((d) => d.name)
  .sort()

const out = {}
for (const ns of namespaces) {
  const nsDir = path.join(effectsRoot, ns)
  const dirs = fs.readdirSync(nsDir, { withFileTypes: true })
    .filter((d) => d.isDirectory())
    .map((d) => d.name)
    .sort()
  for (const name of dirs) {
    const dir = path.join(nsDir, name)
    const defPath = path.join(dir, 'definition.js')
    if (!fs.existsSync(defPath)) continue
    const mod = await import(pathToFileURL(defPath).href)
    const DefClass = mod.default
    const inst = typeof DefClass === 'function' ? new DefClass() : DefClass
    const func = inst.func || name
    const id = `${ns}/${func}`
    const params = {}
    const paramNames = []
    for (const [k, v] of Object.entries(inst.globals || {})) {
      paramNames.push(k)
      params[k] = JSON.parse(JSON.stringify(v))
    }
    const passes = (inst.passes || []).map((p) => JSON.parse(JSON.stringify(p)))
    const textures = JSON.parse(JSON.stringify(inst.textures || {}))
    const shaders = {}
    const fragShaders = {}
    const glslDir = path.join(dir, 'glsl')
    if (fs.existsSync(glslDir)) {
      for (const f of fs.readdirSync(glslDir).sort()) {
        if (f.endsWith('.glsl')) {
          shaders[f.slice(0, -5)] = fs.readFileSync(path.join(glslDir, f), 'utf8')
        } else if (f.endsWith('.frag')) {
          fragShaders[f.slice(0, -5)] = fs.readFileSync(path.join(glslDir, f), 'utf8')
        }
      }
    }
    out[id] = {
      id,
      namespace: inst.namespace || ns,
      func,
      name: inst.name || func,
      description: inst.description || '',
      tags: Array.isArray(inst.tags) ? inst.tags : [],
      externalTexture: inst.externalTexture || null,
      outputTex3d: inst.outputTex3d || null,
      outputGeo: inst.outputGeo || null,
      starter: typeof inst.starter === 'boolean' ? inst.starter : null,
      paramAliases: inst.paramAliases && typeof inst.paramAliases === 'object' ? inst.paramAliases : null,
      params,
      paramNames,
      passes,
      textures,
      shaders,
      fragShaders,
    }
  }
}
process.stdout.write(JSON.stringify(out))
"""


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def compact_json_bytes(value: object) -> bytes:
    return (json.dumps(value, separators=(",", ":"), sort_keys=True) + "\n").encode("utf-8")


def pretty_json_bytes(value: object) -> bytes:
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode("utf-8")


def infer_domain(effect_id: str) -> str:
    ns = effect_id.split("/", 1)[0]
    if effect_id == "render/loopBegin":
        return "loop-begin"
    if effect_id == "render/loopEnd":
        return "loop-end"
    if ns == "synth3d":
        return "volume-generator"
    if ns == "filter3d":
        return "volume-filter"
    if effect_id.startswith("render/render"):
        return "volume-renderer"
    return "image"


def infer_kind(ns: str, passes: list[dict], textures: dict) -> str:
    if ns in ("synth", "synth3d"):
        return "generator"
    if ns == "mixer":
        return "mixer"
    if ns == "render":
        return "render"
    if ns == "points":
        return "filter"
    has_input = any(
        "inputTex" in (p.get("inputs") or {}).values() or "inputTex3d" in (p.get("inputs") or {}).values()
        for p in passes
    )
    if has_input:
        return "filter"
    if textures:
        return "generator"
    return "filter"


def _pass_outputs(render_pass: dict) -> list[str]:
    names = list((render_pass.get("outputs") or {}).keys()) or ["fragColor"]
    if "color" in names and "fragColor" not in names:
        names[names.index("color")] = "fragColor"
    return names


def extract_edition(ref_repo: Path, revision: str) -> tuple[dict, str]:
    tmp = Path(tempfile.mkdtemp(prefix="nm-rust-1x-"))
    try:
        archive = subprocess.run(
            [
                "git",
                "-C",
                str(ref_repo),
                "archive",
                "--format=tar",
                revision,
                "--",
                "shaders/effects",
                "shaders/src",
                "share/palettes.json",
            ],
            check=True,
            capture_output=True,
        )
        subprocess.run(["tar", "-xf", "-", "-C", str(tmp)], input=archive.stdout, check=True)
        # Compute deterministic tree content digest over shaders/effects/
        h = hashlib.sha256()
        eff_root = tmp / "shaders" / "effects"
        for full in sorted(p for p in eff_root.rglob("*") if p.is_file()):
            rel = full.relative_to(eff_root).as_posix()
            raw = full.read_bytes()
            h.update(f"{rel}\0{len(raw)}\0{sha256_hex(raw)}\n".encode("utf-8"))
        content_digest = h.hexdigest()

        pkg = tmp / "package.json"
        if not pkg.exists():
            pkg.write_text('{"type":"module"}\n', encoding="utf-8")

        res = subprocess.run(
            ["node", "--input-type=module", "-e", EXTRACT_SCRIPT, str(tmp)],
            capture_output=True,
            text=True,
        )
        if res.returncode != 0:
            raise RuntimeError(f"node extract failed for {revision}:\n{res.stderr}")
        return json.loads(res.stdout), content_digest
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def build(ref_repo: Path, *, check_only: bool = False) -> None:
    catalog_store: dict[str, dict] = {}
    shader_store: dict[str, dict] = {}
    editions: dict[str, dict] = {}

    for ed in EDITIONS:
        raw_effects, content_digest = extract_edition(ref_repo, ed["revision"])
        ed_effects: dict[str, str] = {}
        ed_programs: dict[str, str] = {}

        for eid in sorted(raw_effects):
            ns = eid.split("/", 1)[0]
            if ns == "render" and eid not in RENDER_ALLOWLIST:
                continue
            eff = raw_effects[eid]
            params = dict(eff.get("params") or {})
            param_names = list(eff.get("paramNames") or params.keys())
            iterated = eid in ITERATED_IDS
            if iterated and "iterationCount" not in params:
                params["iterationCount"] = {
                    "type": "int",
                    "default": 60,
                    "min": 0,
                    "max": 10000,
                    "cpuOnly": True,
                }
                param_names.append("iterationCount")

            defines: dict[str, str] = {}
            for spec in params.values():
                if isinstance(spec, dict) and spec.get("define"):
                    defines[spec["define"]] = "float" if spec.get("type") == "float" else "int"

            source_passes = eff.get("passes") or []
            for p in source_passes:
                for dname, dval in (p.get("defines") or {}).items():
                    defines.setdefault(
                        dname,
                        "int" if isinstance(dval, int) and not isinstance(dval, bool) else "float",
                    )

            shaders = eff.get("shaders") or {}
            frag_shaders = eff.get("fragShaders") or {}
            passes = []
            for idx, p in enumerate(source_passes):
                pass_copy = dict(p)
                prog = pass_copy.get("program")
                pass_copy.setdefault("name", prog or f"pass_{idx}")
                pass_copy.setdefault("program", prog or "")
                pass_copy.setdefault("inputs", {})
                raw_outputs = dict(pass_copy.get("outputs") or {"fragColor": "outputTex"})
                if "color" in raw_outputs and "fragColor" not in raw_outputs:
                    raw_outputs["fragColor"] = raw_outputs.pop("color")
                pass_copy["outputs"] = raw_outputs
                # Match generate_bundle.py: drawMode passes only bind a key when
                # they have a transpiled fragment program (meshRender:render,
                # pointsBillboardRender:deposit_0).
                glsl_src = None
                if prog and prog in shaders and not pass_copy.get("drawMode"):
                    glsl_src = shaders[prog]
                elif prog and prog in frag_shaders and (
                    eid == "render/meshRender"
                    or (eid == "render/pointsBillboardRender" and pass_copy.get("name") == "deposit_0")
                ):
                    glsl_src = frag_shaders[prog]

                if glsl_src is not None:
                    prog_key = f"{eid}:{prog}"
                    pass_copy["key"] = prog_key
                    if prog_key not in ed_programs:
                        prog_defines = dict(defines)
                        if prog_key == "render/pointsBillboardRender:depthKeys":
                            prog_defines["VIEW_MODE"] = "int"
                        ir = emit_typed_ir(
                            glsl_src,
                            outputs=_pass_outputs(pass_copy),
                            varyings=None,
                            runtime_defines=prog_defines,
                            effect_id=eid,
                            adapt_canonical=False,
                        )
                        src_digest = sha256_hex(glsl_src.strip().encode("utf-8"))
                        prog_obj = {
                            "effectId": eid,
                            "program": prog,
                            "sourceSha256": src_digest,
                            "ir": ir,
                        }
                        ir_key = sha256_hex(compact_json_bytes(prog_obj))[:16]
                        shader_store.setdefault(ir_key, prog_obj)
                        ed_programs[prog_key] = ir_key
                else:
                    pass_copy["key"] = None
                passes.append(pass_copy)

            domain = infer_domain(eid)
            loop_role = "begin" if eid == "render/loopBegin" else ("end" if eid == "render/loopEnd" else None)
            definition = {
                "namespace": eff.get("namespace") or ns,
                "func": eff["func"],
                "kind": infer_kind(eff.get("namespace") or ns, source_passes, eff.get("textures") or {}),
                "domain": domain,
                "params": params,
                "paramNames": param_names,
                "textures": eff.get("textures") or {},
                "passes": passes,
                "iterated": iterated,
                "externalTexture": eff.get("externalTexture"),
                "outputTex3d": eff.get("outputTex3d"),
                "outputGeo": eff.get("outputGeo"),
                "loopRole": loop_role,
                "starter": eff.get("starter"),
            }
            if eff.get("paramAliases"):
                definition["paramAliases"] = eff["paramAliases"]

            def_key = sha256_hex(compact_json_bytes(definition))[:16]
            catalog_store.setdefault(def_key, definition)
            ed_effects[eid] = def_key

        editions[ed["version"]] = {
            "version": ed["version"],
            "tag": ed["tag"],
            "revision": ed["revision"],
            "contentDigest": content_digest,
            "effects": ed_effects,
            "programs": ed_programs,
        }

    expected_files: dict[str, bytes] = {
        "editions.json": pretty_json_bytes({"lineMap": LINE_MAP, "editions": editions}),
        "catalog.json": compact_json_bytes(catalog_store),
        "shaders.json": compact_json_bytes(shader_store),
    }

    if check_only:
        for name, expected in expected_files.items():
            path = OUT_DIR / name
            if not path.is_file():
                raise SystemExit(f"Missing legacy 1.x artifact: {path}")
            if path.read_bytes() != expected:
                raise SystemExit(f"Drift detected in legacy 1.x artifact: {path}")
        print(
            f"Verified {len(editions)} immutable legacy 1.x editions "
            f"({len(catalog_store)} unique definitions, {len(shader_store)} unique programs)"
        )
        return

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    for name, content in expected_files.items():
        (OUT_DIR / name).write_bytes(content)
    print(
        f"Built {len(editions)} immutable legacy 1.x editions "
        f"({len(catalog_store)} unique definitions, {len(shader_store)} unique programs)"
    )


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    check_only = "--check" in args
    ref_repo: Path | None = None
    if "--ref-repo" in args:
        idx = args.index("--ref-repo")
        ref_repo = Path(args[idx + 1]).resolve()
    if ref_repo is None:
        env = os.environ.get("NM_REFERENCE_ROOT")
        ref_repo = Path(env).resolve() if env else (REPOSITORY_ROOT.parent / "noisemaker-2.x").resolve()
    build(ref_repo, check_only=check_only)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
