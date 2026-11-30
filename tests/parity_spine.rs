use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use noisemaker_cpu::{ParamValue, RenderOptions, Surface, decode_png, encode_png, render_effect};
use serde_json::Value;

fn javascript_oracle_dir() -> PathBuf {
    let configured = std::env::var_os("NOISEMAKER_JS_CPU_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("crate must have a parent directory")
                .join("noisemaker-for-cpu")
        });
    let directory = configured.canonicalize().unwrap_or_else(|error| {
        panic!(
            "JavaScript parity oracle {} is unavailable ({error}); set NOISEMAKER_JS_CPU_DIR",
            configured.display()
        )
    });
    assert!(
        directory.join("bin/noisemaker-cpu.js").is_file(),
        "{} is not a noisemaker-for-cpu checkout",
        directory.display()
    );
    resolve_oracle_at_contract_revision(directory)
}

const SNAPSHOT: &str = "src/effects/generated/upstream-snapshot.js";

fn contract_revision() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/upstream-param-contract.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "parameter contract {} is unreadable ({error})",
            path.display()
        )
    });
    let value: Value = serde_json::from_str(&text).expect("parameter contract is not valid JSON");
    value["revision"]
        .as_str()
        .expect("parameter contract has no revision")
        .to_string()
}

fn snapshot_revision(checkout: &Path) -> Option<String> {
    let text = fs::read_to_string(checkout.join(SNAPSHOT)).ok()?;
    for line in text.lines() {
        let marker = "export const UPSTREAM_REVISION = \"";
        if let Some(start) = line.find(marker) {
            return Some(
                line[start + marker.len()..]
                    .split('"')
                    .next()
                    .unwrap()
                    .to_string(),
            );
        }
    }
    None
}

fn git_output(checkout: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn contract_commit(checkout: &Path, revision: &str, start: &str) -> Option<String> {
    let log = git_output(
        checkout,
        &[
            "log",
            start,
            &format!("-S{revision}"),
            "--format=%H",
            "--",
            SNAPSHOT,
        ],
    )?;
    for commit in log.split_whitespace() {
        let Some(show) = git_output(checkout, &["show", &format!("{commit}:{SNAPSHOT}")]) else {
            continue;
        };
        if show.contains(&format!("export const UPSTREAM_REVISION = \"{revision}\"")) {
            return Some(commit.to_string());
        }
    }
    None
}

fn extract_oracle(checkout: &Path, commit: &str) -> PathBuf {
    let target = std::env::temp_dir()
        .join("noisemaker-oracle")
        .join(&commit[..12]);
    if target.join(SNAPSHOT).is_file() && target.join("bin/noisemaker-cpu.js").is_file() {
        return target;
    }
    fs::create_dir_all(&target).expect("oracle extraction directory is creatable");
    let archive = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["archive", commit])
        .output()
        .expect("git archive runs");
    assert!(
        archive.status.success(),
        "git archive {commit} failed: {}",
        String::from_utf8_lossy(&archive.stderr)
    );
    let tarball = std::env::temp_dir().join(format!("noisemaker-oracle-{}.tar", &commit[..12]));
    fs::write(&tarball, &archive.stdout).expect("oracle archive is writable");
    let extracted = Command::new("tar")
        .arg("-xf")
        .arg(&tarball)
        .arg("-C")
        .arg(&target)
        .output()
        .expect("tar runs");
    let _ = fs::remove_file(&tarball);
    assert!(
        extracted.status.success(),
        "oracle extraction failed: {}",
        String::from_utf8_lossy(&extracted.stderr)
    );
    assert!(
        target.join(SNAPSHOT).is_file() && target.join("bin/noisemaker-cpu.js").is_file(),
        "oracle extraction at the contract revision lacks a usable oracle: {}",
        target.display()
    );
    target
}

fn resolve_oracle_at_contract_revision(directory: PathBuf) -> PathBuf {
    // Tests run in parallel threads; serialize the git history search and
    // fetch so two threads do not contend for the checkout's git locks.
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    let _gate = GATE
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let contract = contract_revision();
    let oracle_revision = snapshot_revision(&directory).unwrap_or_else(|| {
        panic!(
            "oracle snapshot declares no UPSTREAM_REVISION: {}",
            directory.display()
        )
    });
    if oracle_revision == contract {
        return directory;
    }
    // The pinned revision may predate the contract revision, so the
    // contract-revision commit is a descendant of the checked-out head. The
    // checkout's own history cannot reach it; deepen the checkout from its
    // own origin remote and search the fetched main ref.
    let mut commit = contract_commit(&directory, &contract, "HEAD");
    if commit.is_none() && directory.join(".git").exists() {
        for depth in ["32", "128", "512"] {
            if git_output(
                &directory,
                &["fetch", "--quiet", "--depth", depth, "origin", "main"],
            )
            .is_none()
            {
                break;
            }
            for start in ["refs/remotes/origin/main", "FETCH_HEAD"] {
                commit = contract_commit(&directory, &contract, start);
                if commit.is_some() {
                    break;
                }
            }
            if commit.is_some() {
                break;
            }
        }
    }
    let Some(commit) = commit else {
        panic!(
            "oracle snapshot revision {oracle_revision} does not match the published \
             parameter-contract revision {contract}; check out the oracle at the contract \
             revision before running the gate"
        );
    };
    println!(
        "oracle snapshot revision {oracle_revision} does not match the contract revision \
         {contract}; rendering against the resolved oracle at {} from the oracle repository history",
        &commit[..12]
    );
    extract_oracle(&directory, &commit)
}

fn options() -> RenderOptions {
    RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        ..RenderOptions::default()
    }
}

fn rust_effect(effect: &str) -> Surface {
    let inputs = if matches!(effect, "filter/invert" | "filter/crt") {
        let color = if effect == "filter/crt" {
            [85, 136, 204, 255]
        } else {
            [51, 102, 153, 191]
        };
        BTreeMap::from([(
            "inputTex".into(),
            Surface::from_rgba8(8, 8, &color.repeat(64)).unwrap(),
        )])
    } else {
        BTreeMap::new()
    };
    render_effect(
        effect,
        &BTreeMap::<String, ParamValue>::new(),
        &inputs,
        &options(),
    )
    .unwrap()
}

fn js_effect(effect: &str, javascript_oracle: &Path) -> Surface {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "noisemaker-rust-parity-{}-{nonce}.png",
        effect.replace('/', "-")
    ));
    let input_path = std::env::temp_dir().join(format!("noisemaker-rust-parity-input-{nonce}.png"));
    let mut command = Command::new("node");
    command.arg(javascript_oracle.join("bin/noisemaker-cpu.js"));
    if matches!(effect, "filter/invert" | "filter/crt") {
        let color = if effect == "filter/crt" {
            [85, 136, 204, 255]
        } else {
            [51, 102, 153, 191]
        };
        let input = Surface::from_rgba8(8, 8, &color.repeat(64)).unwrap();
        fs::write(&input_path, encode_png(&input).unwrap()).unwrap();
        command.args(["apply", effect]).arg(&input_path);
    } else {
        command.args(["effect", effect]);
    }
    let output = command
        .args([
            "--width", "8", "--height", "8", "--time", "0.25", "--seed", "1", "--output",
        ])
        .arg(&path)
        .current_dir(javascript_oracle)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "JS oracle failed for {effect}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&path).unwrap();
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&input_path);
    decode_png(&bytes).unwrap()
}

#[test]
#[ignore = "requires a noisemaker-for-cpu checkout; set NOISEMAKER_JS_CPU_DIR and use --ignored"]
fn precision_boundaries_are_byte_exact() {
    let javascript_oracle = javascript_oracle_dir();
    for effect in ["classicNoisedeck/noise", "filter/crt", "synth/pattern"] {
        let rust = rust_effect(effect).to_rgba8();
        let js = js_effect(effect, &javascript_oracle).to_rgba8();
        assert_eq!(rust, js, "{effect}: canonical attachment bytes differ");
    }
}

#[test]
#[ignore = "requires a noisemaker-for-cpu checkout; set NOISEMAKER_JS_CPU_DIR and use --ignored"]
fn three_effect_js_oracle_parity_is_byte_exact() {
    let javascript_oracle = javascript_oracle_dir();
    for effect in ["synth/solid", "filter/invert", "synth/noise"] {
        let rust = rust_effect(effect).to_rgba8();
        let js = js_effect(effect, &javascript_oracle).to_rgba8();
        assert_eq!(rust.len(), js.len(), "shape mismatch for {effect}");
        let (index, delta) = rust
            .iter()
            .zip(&js)
            .enumerate()
            .map(|(index, (&rust, &js))| (index, (i16::from(rust) - i16::from(js)).unsigned_abs()))
            .max_by_key(|(_, delta)| *delta)
            .unwrap();
        assert!(
            delta == 0,
            "{effect}: max delta {delta} at channel {index}: Rust={}, JS={}",
            rust[index],
            js[index]
        );
    }
}
