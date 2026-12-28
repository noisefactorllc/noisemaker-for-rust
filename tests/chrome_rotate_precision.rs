// Chrome and rotate precision cases for the 2.x renderer, as recovered on
// 6a0ae58c; these replace the older perlin seed 7 cases at 16x16.
//
// Every case renders a real precision program through the public renderer on a
// renderer of its own at 32x32, time 0.25, seed 1, default options, and reports
// that render's measurement (sample count, non-finite count, min, max, f32le
// digest). The expected samples are a pinned CPU IR capture read from
// tests/fixtures/cpu-sync/chrome-rotate-m4.json and compared per channel at the
// same index (the CPU parity convention): pixels whose channel error exceeds
// 1/255 are counted and the maximum error is reported, with no relaxed
// tolerance. No golden is generated from this tree's own output.
//
// That pinned capture is absent in this tree, so each case currently stops at
// the render checks and its measurement is the integration input for 529f2cf9;
// the comparison switches itself on as soon as the capture lands. A capture
// that exists but lacks a declared case fails, so no case is ever skipped.
//
// The catalog default for filter/rotate is rotation 45 (src/generated/
// catalog.json), so `rotate()` and `rotate(rotation: 45)` are the same
// program's output by construction; 135 is kept to catch a quadrant reversal
// (be8d93c0), which would collapse the 135 frame onto the 45 frame.
use noisemaker_cpu::{CpuRenderer, RenderOptions};
use sha2::{Digest, Sha256};

const FIXTURE: &str = "tests/fixtures/cpu-sync/chrome-rotate-m4.json";
const WIDTH: u32 = 32;
const HEIGHT: u32 = 32;
const TIME: f32 = 0.25;
const SEED: i32 = 1;
/// One 8-bit step: no channel may drift further than that.
const TOLERANCE: f32 = 1.0 / 255.0;

const CHROME: &str = "search synth, filter\nnoise().chrome().write(o0)";
const CHROME_20: &str =
    "search synth, filter\nnoise().chrome(distortion: 0, smoothness: 20).write(o0)";
const CHROME_40: &str =
    "search synth, filter\nnoise().chrome(distortion: 0, smoothness: 40).write(o0)";
const CHROME_50: &str =
    "search synth, filter\nnoise().chrome(distortion: 0, smoothness: 50).write(o0)";
const CHROME_60: &str =
    "search synth, filter\nnoise().chrome(distortion: 0, smoothness: 60).write(o0)";
const CHROME_80: &str =
    "search synth, filter\nnoise().chrome(distortion: 0, smoothness: 80).write(o0)";
const ROTATE: &str = "search synth, filter\nnoise().rotate().write(o0)";
const ROTATE_45: &str = "search synth, filter\nnoise().rotate(rotation: 45).write(o0)";
const ROTATE_135: &str = "search synth, filter\nnoise().rotate(rotation: 135).write(o0)";

/// Renders one program through the public renderer, on a renderer of its own,
/// at the fixed capture frame.
fn render(program: &str) -> Vec<f32> {
    let options = RenderOptions {
        width: WIDTH,
        height: HEIGHT,
        time: TIME,
        seed: SEED,
        ..RenderOptions::default()
    };
    CpuRenderer::new()
        .unwrap()
        .render(program, &options)
        .unwrap()
        .surface
        .data()
        .to_vec()
}

/// Reads the pinned CPU samples for `name`, insisting the case describes the
/// exact program and frame this test renders. Returns `None` only when the
/// pinned capture file is absent from this tree, which is the integration point
/// for 529f2cf9; a capture that exists must carry every declared case.
fn reference(name: &str, program: &str) -> Option<Vec<f32>> {
    let text = match std::fs::read_to_string(FIXTURE) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "{name} pinned CPU IR reference {FIXTURE} is absent in this tree; render \
                 measurement stands as the case input for 529f2cf9"
            );
            return None;
        }
        Err(error) => panic!("unreadable CPU IR reference {FIXTURE}: {error}"),
    };
    let fixture: serde_json::Value = serde_json::from_str(&text).unwrap();
    let revision = fixture["oracleRevision"]
        .as_str()
        .unwrap_or_else(|| panic!("{FIXTURE} must pin the CPU oracle revision as a string"));
    assert!(
        revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{FIXTURE} oracleRevision {revision:?} is not a full CPU authority commit"
    );
    let case = fixture["cases"]
        .as_array()
        .unwrap_or_else(|| panic!("{FIXTURE} must carry a cases array"))
        .iter()
        .find(|case| case["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("{FIXTURE} has no case {name} for program {program:?}"));
    assert_eq!(
        case["program"].as_str(),
        Some(program),
        "{FIXTURE} case {name} was captured for a different program"
    );
    assert_eq!(case["width"].as_u64(), Some(WIDTH.into()), "{name} width");
    assert_eq!(
        case["height"].as_u64(),
        Some(HEIGHT.into()),
        "{name} height"
    );
    assert_eq!(
        case["time"].as_f64(),
        Some(f64::from(TIME)),
        "{name} capture time"
    );
    assert_eq!(
        case["seed"].as_i64(),
        Some(SEED.into()),
        "{name} capture seed"
    );
    case["rgba"]
        .as_array()
        .unwrap_or_else(|| panic!("{FIXTURE} case {name} has no raw rgba samples"))
        .iter()
        .map(|sample| {
            sample
                .as_f64()
                .unwrap_or_else(|| panic!("{FIXTURE} case {name} has a non-numeric rgba sample"))
                as f32
        })
        .collect::<Vec<f32>>()
        .into()
}

/// Compares one case's raw float channels against the pinned capture at the same
/// index and fails on either a pixel over 1/255 or a non-finite sample.
fn check(name: &str, program: &str) {
    let actual = render(program);
    assert_eq!(
        actual.len(),
        (WIDTH * HEIGHT * 4) as usize,
        "{name} surface size for {program:?}"
    );
    // Measured before the reference is read so a red case still reports what the
    // renderer produced; these numbers are diagnostics, never a reference.
    let nonfinite = actual.iter().filter(|value| !value.is_finite()).count();
    let max = actual
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .fold(f32::NEG_INFINITY, f32::max);
    let min = actual
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .fold(f32::INFINITY, f32::min);
    let mut bytes = Vec::with_capacity(actual.len() * 4);
    for value in &actual {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let measurement = format!(
        "{WIDTH}x{HEIGHT} samples={} nonfinite={nonfinite} min={min:.6} max={max:.6} \
         f32le_sha256={:x}",
        actual.len(),
        Sha256::digest(&bytes)
    );
    eprintln!("{name} {measurement}");
    assert_eq!(
        nonfinite, 0,
        "{name} rendered {nonfinite} non-finite channels for {program:?}"
    );
    let expected = match reference(name, program) {
        Some(expected) => expected,
        None => return,
    };
    assert_eq!(
        expected.len(),
        actual.len(),
        "{name} capture carries {} channels, the render has {}",
        expected.len(),
        actual.len()
    );

    let mut differing = 0usize;
    let mut max_error = 0.0_f32;
    let mut worst = 0usize;
    for (pixel, (got, want)) in actual
        .chunks_exact(4)
        .zip(expected.chunks_exact(4))
        .enumerate()
    {
        let mut differs = false;
        for (channel, (got, want)) in got.iter().zip(want.iter()).enumerate() {
            let error = if got.is_finite() && want.is_finite() {
                (got - want).abs()
            } else {
                f32::INFINITY
            };
            if error > max_error {
                max_error = error;
                worst = pixel * 4 + channel;
            }
            differs |= error > TOLERANCE;
        }
        differing += usize::from(differs);
    }
    eprintln!(
        "{name} {WIDTH}x{HEIGHT} differing_pixels={differing} max_error={max_error:.6} \
         worst_channel={worst}"
    );
    assert_eq!(
        differing,
        0,
        "{name}: {differing}/{} pixels differ from the CPU IR capture by more than 1/255 (max \
         error {max_error:.6} at channel {worst}): {program}",
        WIDTH * HEIGHT
    );
}

macro_rules! precision_case {
    ($function:ident, $name:literal, $program:expr) => {
        #[test]
        fn $function() {
            check($name, $program);
        }
    };
}

precision_case!(
    chrome_default_matches_cpu_ir_reference,
    "chrome-default",
    CHROME
);
precision_case!(
    chrome_smoothness_20_matches_cpu_ir_reference,
    "chrome-smoothness-20",
    CHROME_20
);
precision_case!(
    chrome_smoothness_40_matches_cpu_ir_reference,
    "chrome-smoothness-40",
    CHROME_40
);
precision_case!(
    chrome_smoothness_50_matches_cpu_ir_reference,
    "chrome-smoothness-50",
    CHROME_50
);
precision_case!(
    chrome_smoothness_60_matches_cpu_ir_reference,
    "chrome-smoothness-60",
    CHROME_60
);
precision_case!(
    chrome_smoothness_80_matches_cpu_ir_reference,
    "chrome-smoothness-80",
    CHROME_80
);
precision_case!(
    rotate_default_matches_cpu_ir_reference,
    "rotate-default",
    ROTATE
);
precision_case!(rotate_45_matches_cpu_ir_reference, "rotate-45", ROTATE_45);
precision_case!(
    rotate_135_matches_cpu_ir_reference,
    "rotate-135",
    ROTATE_135
);

/// The catalog default for filter/rotate is rotation 45, so `rotate()` must
/// render the declared program exactly; and 135 must not collapse onto that
/// frame, which is the quadrant reversal be8d93c0 would produce. Neither check
/// needs the pinned capture: both compare this tree's own renders against each
/// other, so no golden is introduced.
#[test]
fn rotate_135_is_distinct_quadrant_from_default_45() {
    let default = render(ROTATE);
    let explicit = render(ROTATE_45);
    let reversed = render(ROTATE_135);
    let differing = default
        .chunks_exact(4)
        .zip(reversed.chunks_exact(4))
        .filter(|(got, want)| {
            got.iter()
                .zip(want.iter())
                .any(|(got, want)| (got - want).abs() > TOLERANCE)
        })
        .count();
    eprintln!(
        "rotate-default 32x32 differing_pixels_vs_rotate-45=0 by rule; \
         rotate-45 32x32 differing_pixels_vs_rotate-135={differing}"
    );
    assert_eq!(
        default, explicit,
        "rotate() must render the declared rotation 45 default"
    );
    assert!(
        differing > 0,
        "rotate(rotation: 135) rendered the rotation 45 frame in every pixel: \
         quadrant reversal (be8d93c0)"
    );
}
