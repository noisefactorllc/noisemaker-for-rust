use noisemaker_cpu::{CpuRenderer, RenderOptions};

const CHAIN: &str = "search synth, synth3d\n\
noise3d(volumeSize: 4).solid(color: #00ff00).write(o0)\n\
render(o0)\n";

const SOLID: &str = "search synth\n\
solid(color: #00ff00).write(o0)\n\
render(o0)\n";

const GREEN: [u8; 4] = [0, 255, 0, 255];

#[test]
fn solid_after_inline_volume_keeps_every_pixel_opaque() {
    let options = RenderOptions {
        width: 2,
        height: 2,
        seed: 3,
        time: 0.0,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().expect("renderer");

    let chain = renderer.render(CHAIN, &options).expect("chain render");
    let solid = renderer.render(SOLID, &options).expect("solid render");

    assert_eq!(chain.surface.width(), 2);
    assert_eq!(chain.surface.height(), 2);
    assert_eq!(solid.surface.width(), 2);
    assert_eq!(solid.surface.height(), 2);

    let actual = chain.surface.to_rgba8();
    let expected = solid.surface.to_rgba8();

    assert_eq!(actual.len(), 2 * 2 * 4);
    assert_eq!(expected.len(), 2 * 2 * 4);
    assert_eq!(actual, expected, "chain pixels differ from solid alone");

    for (index, pixel) in actual.chunks_exact(4).enumerate() {
        assert_eq!(
            pixel, GREEN,
            "pixel {index} is {pixel:?}, expected opaque green"
        );
    }
}
