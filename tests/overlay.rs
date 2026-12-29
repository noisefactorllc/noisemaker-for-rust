use noisemaker_cpu::{CpuRenderer, OneShot, RenderOptions, render_overlay};
use sha2::{Digest, Sha256};

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn current_film_shaders_render_immediately_without_a_cached_overlay() {
    // The current CPU reference renders these programs directly in both modes.
    for (effect, base, expected) in [
        (
            "fibers",
            "#000",
            "35739e31bdd16a381c0798319db572b25484800cfdf1144d624395d79f75310e",
        ),
        (
            "scratches",
            "#000",
            "110fa6678696ffa43f8bb22eaa6825aa8fd1122807b2da42d349a4a328b1c23f",
        ),
        (
            "strayHair",
            "#fff",
            "1fea5ecd5a1eabb0a5082b24a89d1d5e58c19c43824168c4ee3fd2335b858203",
        ),
    ] {
        let source = format!(
            "search synth,filter; solid(color:{base}).{effect}(density:1,seed:7,alpha:1).write(o0)"
        );
        let mut renderer = CpuRenderer::new().unwrap();
        for one_shot in [OneShot::Initial, OneShot::Ready] {
            let options = RenderOptions {
                width: 16,
                height: 16,
                ..options(one_shot)
            };
            let frame = renderer.render(&source, &options).unwrap().surface;
            assert_eq!(hash(&frame.to_rgba8()), expected, "{effect} {one_shot:?}");
            assert_eq!(renderer.cpu_texture_cache_stats().entries, 0);
        }
    }
}

#[test]
fn legacy_ready_overlays_match_exact_oracle_hashes_and_are_deterministic() {
    for (effect, base, ready_hash, initial_hash, overlay_hash) in [
        (
            "fibers",
            "#000",
            "f848376d1f36bb8b2d8fe0234ecef34c096230eddec8be4cd8ef5986695ec803",
            "9503245a0161a939de15c2414db2d336e761822fa6cff8136e4148f58f1f782e",
            "72f7299bc6cb648a061ed420260abd8e9a74be8de249bb370e949f1e3eb39684",
        ),
        (
            "scratches",
            "#000",
            "419a366e89b56701e6b74134342c30b499ddf33f599f9c5cc9613fa8e8cb540c",
            "9503245a0161a939de15c2414db2d336e761822fa6cff8136e4148f58f1f782e",
            "f7bfc643afb5347f29dd673c90169d221ef32c1ecae4364fe847c93f18ffbf72",
        ),
        (
            "strayHair",
            "#fff",
            "f63e9d512329ac09335f25ba08d1895db43d30511430071fc9ef41618b6a82f0",
            "5f4ecdb7b71c3e403983fe405cddcdc2f2576b655fdb3e80d94a6f7c32e58bc2",
            "f7441a58f490ec34254403a60ddc0b34c3e7cb756f40428d889126019c61f90e",
        ),
    ] {
        let effect_id = format!("filter/{effect}");
        let first = render_overlay(&effect_id, 16, 16, 7, 1.0)
            .unwrap()
            .to_rgba8();
        let second = render_overlay(&effect_id, 16, 16, 7, 1.0)
            .unwrap()
            .to_rgba8();
        assert_eq!(hash(&first), overlay_hash, "raw {effect}");
        assert_eq!(first, second, "raw {effect}");
        assert!(first.chunks_exact(4).any(|pixel| pixel[3] != 0), "{effect}");
        for (one_shot, expected) in [
            (OneShot::Ready, ready_hash),
            (OneShot::Initial, initial_hash),
        ] {
            let mut renderer = CpuRenderer::new().unwrap();
            let output = renderer.render(
                &format!("search synth,filter; shaders 1; solid(color:{base}).{effect}(density:1,seed:7,alpha:1).write(o0)"),
                &RenderOptions { width: 16, height: 16, time: 0.25, seed: 1, one_shot, ..RenderOptions::default() },
            ).unwrap().surface.to_rgba8();
            assert_eq!(hash(&output), expected, "{effect} {one_shot:?}");
        }
    }
}

fn options(one_shot: OneShot) -> RenderOptions {
    RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        one_shot,
        ..RenderOptions::default()
    }
}

#[test]
fn initial_mode_is_clear_passthrough_and_does_not_touch_cache() {
    let mut renderer = CpuRenderer::with_cpu_texture_cache_byte_limit(1024).unwrap();
    let result = renderer
        .render(
            "search synth,filter; shaders 1; solid(color:#2b2b2b).scratches(density:1,seed:7,alpha:1).write(o0)",
            &options(OneShot::Initial),
        )
        .unwrap();
    assert_eq!(&result.surface.to_rgba8()[..4], &[43, 43, 43, 255]);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 0);
    assert_eq!(renderer.cpu_texture_cache_stats().bytes, 0);
}

#[test]
fn cache_key_hits_misses_evicts_refreshes_and_clears() {
    let mut renderer = CpuRenderer::with_cpu_texture_cache_byte_limit(1024).unwrap();
    let render = |renderer: &mut CpuRenderer, effect: &str, seed: i32, density: f32| {
        renderer.render(
            &format!("search synth,filter; shaders 1; solid(color:#000).{effect}(density:{density},seed:{seed},alpha:1).write(o0)"),
            &options(OneShot::Ready),
        ).unwrap().surface.to_rgba8()
    };
    let fibers = render(&mut renderer, "fibers", 7, 1.0);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 1);
    assert_eq!(renderer.cpu_texture_cache_stats().bytes, 1024);
    assert_eq!(render(&mut renderer, "fibers", 7, 1.0), fibers);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 1);
    render(&mut renderer, "scratches", 7, 1.0);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 1);
    render(&mut renderer, "fibers", 8, 1.0);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 1);
    render(&mut renderer, "fibers", 8, 0.5);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 1);
    renderer.clear_cpu_texture_cache();
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 0);
    assert_eq!(renderer.cpu_texture_cache_stats().bytes, 0);
    assert_eq!(render(&mut renderer, "fibers", 7, 1.0), fibers);
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 1);
    renderer.dispose();
    assert_eq!(renderer.cpu_texture_cache_stats().entries, 0);
}

#[test]
fn zero_and_oversized_limits_leave_entries_uncached() {
    for limit in [0, 1023] {
        let mut renderer = CpuRenderer::with_cpu_texture_cache_byte_limit(limit).unwrap();
        renderer
            .render(
                "search synth,filter; shaders 1; solid(color:#000).fibers(density:1,seed:7,alpha:1).write(o0)",
                &options(OneShot::Ready),
            )
            .unwrap();
        assert_eq!(renderer.cpu_texture_cache_stats().entries, 0);
        assert_eq!(renderer.cpu_texture_cache_stats().bytes, 0);
        assert_eq!(renderer.cpu_texture_cache_stats().byte_limit, limit);
    }
}

fn overlay(effect: &str, width: u32, height: u32, seed: i32, density: f32) -> Vec<u8> {
    render_overlay(effect, width, height, seed, density)
        .unwrap()
        .data()
        .iter()
        .map(|value| (value * 255.0).round() as u8)
        .collect()
}

#[test]
fn overlay_renders_once_per_call_and_repeats_bit_for_bit() {
    // The overlay is a pure function of its arguments: two calls in a row, and a
    // call interleaved with a different effect, all return the same bytes.
    for effect in ["filter/fibers", "filter/scratches", "filter/strayHair"] {
        let first = overlay(effect, 32, 32, 7, 1.0);
        let second = overlay(effect, 32, 32, 7, 1.0);
        assert_eq!(first, second, "{effect} repeat");
        assert!(first.chunks(4).any(|texel| texel[3] != 0), "{effect} empty");
        overlay("filter/scratches", 32, 32, 3, 0.5);
        assert_eq!(
            overlay(effect, 32, 32, 7, 1.0),
            first,
            "{effect} interleaved"
        );
    }
    // The overlay is prepared once and never cached between calls: the same
    // arguments after a differently sized render still hash to the same bytes,
    // and a different effect hashes to something else (so the check is not
    // satisfied by an all-zero canvas).
    let expected = hash(&overlay("filter/fibers", 16, 16, 7, 1.0));
    let other = hash(&overlay("filter/strayHair", 16, 16, 2, 1.0));
    overlay("filter/fibers", 40, 24, 7, 1.0);
    assert_eq!(hash(&overlay("filter/fibers", 16, 16, 7, 1.0)), expected);
    assert_ne!(other, expected);
}

#[test]
fn overlay_keeps_the_requested_size_and_an_opaque_free_alpha_range() {
    for (width, height) in [(1_u32, 1_u32), (8, 3), (16, 16), (37, 5)] {
        let surface = render_overlay("filter/scratches", width, height, 7, 1.0).unwrap();
        assert_eq!((surface.width(), surface.height()), (width, height));
        assert_eq!(surface.data().len(), (width * height * 4) as usize);
        for texel in surface.data().chunks(4) {
            assert!(texel.iter().all(|value| (0.0..=1.0).contains(value)));
        }
        // Small canvases still receive strokes, so an empty result means the
        // trace loop silently dropped every segment.
        assert!(
            surface.data().chunks(4).any(|texel| texel[3] > 0.0),
            "{width}x{height} empty"
        );
    }
}

#[test]
fn overlay_seed_zero_is_promoted_and_density_changes_the_stroke_cloud() {
    // seed 0 is promoted to 1 so the first RNG word is never degenerate.
    assert_eq!(
        overlay("filter/strayHair", 16, 16, 0, 1.0),
        overlay("filter/strayHair", 16, 16, 1, 1.0)
    );
    // A different seed redraws everything, while a smaller density covers fewer
    // texels for the dense fiber effect.
    assert_ne!(
        overlay("filter/fibers", 16, 16, 7, 1.0),
        overlay("filter/fibers", 16, 16, 8, 1.0)
    );
    let covered = |density: f32| {
        overlay("filter/fibers", 32, 32, 7, density)
            .chunks(4)
            .filter(|texel| texel[3] != 0)
            .count()
    };
    assert!(covered(0.1) < covered(1.0));
}
