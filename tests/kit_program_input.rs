//! Regression: the exported kit's `program.dsl` intake must render through the
//! production offline CLI, and must refuse malformed programs before writing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use noisemaker_cpu::decode_png;

static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "noisemaker-rs-kit-{label}-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_noisemaker-rs"))
}

/// The program file name the Deck kit injects; read from the kit contract so the
/// test fails if the export target moves away from `program.dsl`.
fn injected_program_name() -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("export-kit/kit.config.json")).expect("read kit.config.json"),
    )
    .expect("kit.config.json is valid json");
    assert_eq!(config["inject"]["type"], "dsl-file");
    config["inject"]["target"]
        .as_str()
        .expect("inject.target string")
        .to_owned()
}

fn assert_real_8x8(path: &Path) {
    let surface = decode_png(&fs::read(path).unwrap()).unwrap();
    assert_eq!((surface.width(), surface.height()), (8, 8));
    let pixels = surface.data();
    assert_eq!(pixels.len(), 8 * 8 * 4);
    let mut colors = std::collections::BTreeSet::new();
    for pixel in pixels.chunks_exact(4) {
        assert!(pixel.iter().all(|channel| channel.is_finite()));
        assert!(pixel.iter().all(|channel| (0.0..=1.0).contains(channel)));
        assert!(pixel[3] > 0.0, "kit render produced transparent pixels");
        colors.insert([pixel[0].to_bits(), pixel[1].to_bits(), pixel[2].to_bits()]);
    }
    assert!(
        colors.len() > 1,
        "kit render collapsed to a single flat color"
    );
}

#[test]
fn kit_program_dsl_renders_at_eight_by_eight_and_refuses_malformed_programs() {
    // Lay out a kit root the way the export does: the program sits beside the
    // engine and the documented command is run from that directory.
    let root = temp_dir("deck");
    let program_name = injected_program_name();
    let program = root.join(&program_name);
    fs::write(
        &program,
        "search synth\nnoise(seed: 7).write(o0)\nrender(o0)\n",
    )
    .unwrap();

    let rendered = cli()
        .current_dir(&root)
        .args(["run", &program_name, "--width", "8", "--height", "8"])
        .args(["--output", "out.png"])
        .output()
        .unwrap();
    assert!(
        rendered.status.success(),
        "kit invocation failed: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    assert!(
        rendered.stderr.is_empty(),
        "kit invocation warned: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    assert_real_8x8(&root.join("out.png"));

    // A second run of the same program.dsl must reproduce the same bytes.
    let repeat = cli()
        .current_dir(&root)
        .args(["run", &program_name, "--width", "8", "--height", "8"])
        .args(["--output", "repeat.png"])
        .output()
        .unwrap();
    assert!(repeat.status.success());
    assert_eq!(
        fs::read(root.join("out.png")).unwrap(),
        fs::read(root.join("repeat.png")).unwrap(),
        "kit render is not deterministic"
    );

    // Malformed DSL must be refused with the stable prefix and must not create
    // or clobber an output file.
    fs::write(
        &program,
        "search synth\nnoise(seed: 7).write(o0)\nrender(o0)\nnot a program\n",
    )
    .unwrap();
    let refused = cli()
        .current_dir(&root)
        .args(["run", &program_name, "--width", "8", "--height", "8"])
        .args(["--output", "refused.png"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "malformed DSL was accepted");
    assert!(stderr.contains("noisemaker-rs:"), "{stderr}");
    assert!(!root.join("refused.png").exists(), "{stderr}");

    fs::remove_dir_all(root).unwrap();
}
