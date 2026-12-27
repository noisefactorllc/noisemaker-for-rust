use noisemaker_cpu::external_input::MidiChannelState;
use noisemaker_cpu::{
    AudioState, CpuRenderer, ExternalInputs, MeshData, RenderError, RenderOptions,
    pack_mesh_data_for_textures, parse_obj,
};

fn options() -> RenderOptions {
    RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        ..RenderOptions::default()
    }
}

#[test]
fn newton_relaxation_completes_within_the_pixel_budget() {
    let frame = CpuRenderer::new()
        .unwrap()
        .render(
            "search synth; newton(relaxation:2).write(o0); render(o0)",
            &options(),
        )
        .unwrap();
    assert_eq!(frame.surface.to_rgba8(), [0, 0, 0, 255].repeat(64));
}

#[test]
fn renderer_a_voxel_ray_through_an_edge_shows_the_face_its_neighbors_leave_exposed() {
    // A voxel ray that passes through the edge shared by two cell boundaries
    // crosses both at one distance and enters the cell beyond the edge.
    // Whether the two crossings compare equal depends on rounding. On the
    // center column of an odd-width orthographic frame the ray's x and z
    // crossings are equal at every step, so the cell there must show the
    // first face its neighbors leave exposed, not the first crossed axis in
    // y, x, z order. A white cliff lit along its transformed normal shows this: every face
    // the pixels beside the center column show, the center column must show
    // too.
    const WIDTH: u32 = 129;
    const HEIGHT: u32 = 129;
    let width = WIDTH as usize;
    let height = HEIGHT as usize;
    let mut renderer = CpuRenderer::new().unwrap();
    let cliff = "search synth, filter, synth3d, render\ngradient(type: linear, color1: #000000, color2: #ffffff).threshold(level: 0.5, sharpness: 1).write(o1)\nsolid(color: #ffffff).write(o2)\nheightmap3d(heightTex: read(o1), tex: read(o2), volumeSize: x16, heightScale: 1, baseHeight: 0).renderLandscape3d(lightDirection: vec3(-0.707107, -0.408248, 0.57735), ambient: 0, diffuseIntensity: 1, specularIntensity: 0, bgAlpha: 0).write(o0)\nrender(o0)";
    let options = RenderOptions {
        width: WIDTH,
        height: HEIGHT,
        ..RenderOptions::default()
    };
    let frame = renderer.render(cliff, &options).unwrap().surface.to_rgba8();
    let pixel = |x: usize, y: usize| -> [u8; 4] {
        let offset = (y * width + x) * 4;
        [
            frame[offset],
            frame[offset + 1],
            frame[offset + 2],
            frame[offset + 3],
        ]
    };
    let white = [255u8, 255, 255, 255];
    let middle = (width - 1) / 2;
    let mut face_rows = Vec::new();
    for y in 0..height {
        if pixel(middle - 1, y) == white && pixel(middle + 1, y) == white {
            face_rows.push(y);
        }
    }
    assert!(
        face_rows.len() > 8,
        "the center column must cross lit faces through voxel edges, saw {} rows",
        face_rows.len()
    );
    let off_face: Vec<usize> = face_rows
        .iter()
        .copied()
        .filter(|y| pixel(middle, *y) != white)
        .collect();
    assert!(
        off_face.is_empty(),
        "the center column looks at lit faces through voxel edges, and {} of its {} pixels there show {:?}",
        off_face.len(),
        face_rows.len(),
        pixel(middle, off_face[0])
    );
}

#[test]
fn renderer_renders_solid_and_generator_filter_literal_pixels() {
    let mut renderer = CpuRenderer::new().unwrap();
    let solid = renderer
        .render(
            "search synth; solid(color:#336699, alpha:.5).write(o0); render(o0)",
            &options(),
        )
        .unwrap();
    assert_eq!(&solid.surface.to_rgba8()[..4], &[25, 51, 76, 128]);
    let inverted = renderer
        .render(
            "search synth,filter; solid(color:#336699).invert().write(o0)",
            &options(),
        )
        .unwrap();
    assert_eq!(&inverted.surface.to_rgba8()[..4], &[204, 153, 102, 255]);
}

#[test]
fn renderer_value_and_partial_bindings_equal_expanded_program() {
    let mut renderer = CpuRenderer::new().unwrap();
    let expanded = renderer
        .render(
            "search synth; solid(color:#369, alpha:.5).write(o0)",
            &options(),
        )
        .unwrap();
    let bound = renderer
        .render(
            "search synth; let alpha=.25*2; let base=solid(color:#369); base(alpha:alpha).write(o0)",
            &options(),
        )
        .unwrap();
    assert_eq!(expanded.surface, bound.surface);
}

#[test]
fn renderer_wires_mixer_surface_parameters() {
    let mut renderer = CpuRenderer::new().unwrap();
    let result = renderer
        .render(
            "search synth,mixer; solid(color:#f00).write(o0); solid(color:#0f0).write(o1); read(o0).blendMode(tex:o1, mode:multiply, mix:100).write(o2); render(o2)",
            &options(),
        )
        .unwrap();
    assert_eq!((result.surface.width(), result.surface.height()), (8, 8));
    assert!(result.surface.data().iter().all(|value| value.is_finite()));
    assert_ne!(&result.surface.to_rgba8()[..4], &[255, 0, 0, 255]);
}

#[test]
fn renderer_honors_default_last_write_and_explicit_earlier_target() {
    let source = "search synth; solid(color:#f00).write(o0); solid(color:#0f0).write(o1)";
    let mut renderer = CpuRenderer::new().unwrap();
    let defaulted = renderer.render(source, &options()).unwrap();
    assert_eq!(&defaulted.surface.to_rgba8()[..4], &[0, 255, 0, 255]);
    let explicit = renderer
        .render(&format!("{source}; render(o0)"), &options())
        .unwrap();
    assert_eq!(&explicit.surface.to_rgba8()[..4], &[255, 0, 0, 255]);
}

#[test]
fn renderer_returns_typed_unwritten_and_missing_mixer_surface_errors() {
    let mut renderer = CpuRenderer::new().unwrap();
    let unwritten = renderer
        .render("search synth; render(o3)", &options())
        .unwrap_err();
    assert!(matches!(unwritten, RenderError::UnwrittenSurface { ref surface } if surface == "o3"));
    let read = renderer
        .render("search filter; read(o2).invert().write(o0)", &options())
        .unwrap_err();
    assert!(matches!(read, RenderError::UnwrittenSurface { ref surface } if surface == "o2"));
    let mixer = renderer
        .render(
            "search synth,mixer; solid().write(o0); read(o0).blendMode(tex:o2).write(o1)",
            &options(),
        )
        .unwrap_err();
    assert!(
        matches!(mixer, RenderError::MissingSurfaceInput { ref surface, .. } if surface == "o2")
    );
}

#[test]
fn compile_failures_are_transparent_dsl_errors_before_execution() {
    let mut renderer = CpuRenderer::new().unwrap();
    for source in [
        "search synth; solid(); render(o0)",
        "search filter; invert().write(o0)",
    ] {
        assert!(matches!(
            renderer.render(source, &options()),
            Err(RenderError::Dsl(_))
        ));
    }
}

#[test]
fn independent_chains_do_not_share_current_images() {
    let mut renderer = CpuRenderer::new().unwrap();
    let result = renderer
        .render(
            "search synth; solid(color:#f00).write(o0); solid(color:#00f).write(o1); render(o1)",
            &options(),
        )
        .unwrap();
    assert_eq!(&result.surface.to_rgba8()[..4], &[0, 0, 255, 255]);
}

#[test]
fn repeated_render_calls_do_not_retain_named_surfaces() {
    let mut renderer = CpuRenderer::new().unwrap();
    renderer
        .render("search synth; solid().write(o0)", &options())
        .unwrap();
    let error = renderer
        .render("search synth; render(o0)", &options())
        .unwrap_err();
    assert!(matches!(error, RenderError::UnwrittenSurface { ref surface } if surface == "o0"));
}

// --- GAP-045/046/047: new grammar forms render like their plain programs ------

#[test]
fn renderer_subchain_blocks_render_like_their_flattened_chains() {
    let mut renderer = CpuRenderer::new().unwrap();
    let flat = "search synth, filter\nnoise(seed: 1).invert().posterize(levels: 4).write(o0)\nrender(o0)\n";
    let accepted = [
        "search synth, filter\nnoise(seed: 1).subchain(name: \"look\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(\"look\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(id: \"sc1\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(name: \"look\", id: \"sc1\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain() { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        // An unparser-style multiline body.
        "search synth, filter\n\nnoise()\n  .subchain(name: \"look\") {\n    .invert()\n    .posterize(levels: 4)\n  }\n  .write(o0)\n\nrender(o0)",
    ];
    let baseline = renderer
        .render(flat, &options())
        .unwrap()
        .surface
        .to_rgba8();
    for source in accepted {
        let rendered = renderer
            .render(source, &options())
            .unwrap()
            .surface
            .to_rgba8();
        assert_eq!(rendered, baseline, "{source}");
    }
}

#[test]
fn renderer_a_loop_in_a_subchain_renders_like_the_untouched_expansion() {
    let mut renderer = CpuRenderer::new().unwrap();
    let baseline = renderer.render("search synth, filter, render\nnoise(seed: 1).loopBegin(iterationCount: 2).blur().loopEnd().write(o0)\nrender(o0)\n", &options()).unwrap().surface.to_rgba8();
    let touched = renderer.render("search synth, filter, render\nnoise(seed: 1).subchain(name: \"feedback loop\", id: \"fb1\") { .loopBegin(iterationCount: 2) .blur() .loopEnd() }.write(o0)\nrender(o0)\n", &options()).unwrap().surface.to_rgba8();
    assert_eq!(touched, baseline);
}

#[test]
fn renderer_two_loop_regions_in_one_chain_share_the_chain_scoped_accumulator() {
    let mut renderer = CpuRenderer::new().unwrap();
    // Adjacent loop regions share the chain-scoped accumulator, whose content
    // equals the region input there, so each region passes the image through.
    let single = renderer
        .render(
            "search synth, render\nperlin(seed: 1).loopBegin().loopEnd().write(o0)\nrender(o0)\n",
            &options(),
        )
        .unwrap()
        .surface
        .to_rgba8();
    let pair = renderer
        .render(
            "search synth, render\nperlin(seed: 1).loopBegin().loopEnd().loopBegin().loopEnd().write(o0)\nrender(o0)\n",
            &options(),
        )
        .unwrap()
        .surface
        .to_rgba8();
    assert_eq!(pair, single);

    // A step between the two regions makes the shared feedback observable: the
    // second region reads the first region's accumulator, which still holds the
    // pre-invert image, so the chain is not the flattened fresh-per-region form.
    let shared = renderer
        .render(
            "search synth, filter, render\nperlin(seed: 1).loopBegin(alpha: 100).loopEnd().invert().loopBegin(alpha: 100).loopEnd().write(o0)\nrender(o0)\n",
            &options(),
        )
        .unwrap()
        .surface
        .to_rgba8();
    let fresh = renderer
        .render(
            "search synth, filter, render\nperlin(seed: 1).loopBegin(alpha: 100).loopEnd().write(o1)\nread(o1).invert().loopBegin(alpha: 100).loopEnd().write(o0)\nrender(o0)\n",
            &options(),
        )
        .unwrap()
        .surface
        .to_rgba8();
    assert_ne!(shared, fresh);
}

#[test]
fn renderer_repeated_stateful_instances_render_like_their_flattened_per_instance_programs() {
    let mut renderer = CpuRenderer::new().unwrap();
    let pairs = [
        (
            "search synth, mixer\nreactionDiffusion(zoom: x4).blendMode(tex: reactionDiffusion(zoom: x16)).write(o0)\nrender(o0)\n",
            "search synth, mixer\nreactionDiffusion(zoom: x16).write(o2)\nreactionDiffusion(zoom: x4).blendMode(tex: read(o2)).write(o0)\nrender(o0)\n",
        ),
        (
            "search synth, mixer\nnoise(seed: 1).blendMode(tex: reactionDiffusion(zoom: x4)).blendMode(tex: reactionDiffusion(zoom: x16)).write(o0)\nrender(o0)\n",
            "search synth, mixer\nreactionDiffusion(zoom: x4).write(o2)\nreactionDiffusion(zoom: x16).write(o3)\nnoise(seed: 1).blendMode(tex: read(o2)).blendMode(tex: read(o3)).write(o0)\nrender(o0)\n",
        ),
        (
            "search synth, mixer\nreactionDiffusion(zoom: x4).blendMode(tex: reactionDiffusion()).blendMode(tex: reactionDiffusion(zoom: x16)).write(o0)\nrender(o0)\n",
            "search synth, mixer\nreactionDiffusion().write(o2)\nreactionDiffusion(zoom: x16).write(o3)\nreactionDiffusion(zoom: x4).blendMode(tex: read(o2)).blendMode(tex: read(o3)).write(o0)\nrender(o0)\n",
        ),
        (
            "search synth, filter\nnoise(seed: 1).watercolor().watercolor().write(o0)\nrender(o0)\n",
            "search synth, filter\nnoise(seed: 1).watercolor().write(o1)\nread(o1).watercolor().write(o0)\nrender(o0)\n",
        ),
        (
            "search synth, mixer\nreactionDiffusion(zoom: x4).blendMode(tex: cellularAutomata(zoom: x16)).write(o0)\nrender(o0)\n",
            "search synth, mixer\ncellularAutomata(zoom: x16).write(o2)\nreactionDiffusion(zoom: x4).blendMode(tex: read(o2)).write(o0)\nrender(o0)\n",
        ),
        (
            "search synth, mixer\nnoise(seed: 1).blendMode(tex: reactionDiffusion(zoom: x4)).blendMode(tex: cellularAutomata(zoom: x16)).write(o0)\nrender(o0)\n",
            "search synth, mixer\ncellularAutomata(zoom: x16).write(o2)\nreactionDiffusion(zoom: x4).write(o3)\nnoise(seed: 1).blendMode(tex: read(o3)).blendMode(tex: read(o2)).write(o0)\nrender(o0)\n",
        ),
    ];
    for (inline, flat) in pairs {
        let rendered = renderer
            .render(inline, &options())
            .unwrap()
            .surface
            .to_rgba8();
        let flattened = renderer
            .render(flat, &options())
            .unwrap()
            .surface
            .to_rgba8();
        assert_eq!(rendered, flattened, "{inline}");
    }
}

#[test]
fn external_midi_invalid_events_leave_the_active_note_unchanged() {
    let mut channel = MidiChannelState::new();
    channel.note_on(60, 100);
    channel.poly_pressure[60] = 57;
    let snapshot = |channel: &MidiChannelState| {
        (
            channel.key,
            channel.velocity,
            channel.gate,
            channel.keys,
            channel.poly_pressure,
        )
    };
    let original = snapshot(&channel);

    channel.note_on(128, 95);
    assert_eq!(snapshot(&channel), original);
    channel.note_on(61, 128);
    assert_eq!(snapshot(&channel), original);
    channel.note_off(Some(128));
    assert_eq!(snapshot(&channel), original);

    channel.note_off(Some(60));
    assert_eq!((channel.key, channel.velocity, channel.gate), (60, 100, 0));
    assert_eq!(channel.keys[60], 0);
    assert_eq!(channel.poly_pressure[60], 0);
}

#[test]
fn external_audio_sanitizes_normalized_samples_and_rejects_wrong_lengths() {
    let mut samples = [0.25; 128];
    samples[..5].copy_from_slice(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5, 1.5]);
    let mut audio = AudioState::default();

    audio.set_waveform(&samples).unwrap();
    audio.set_spectrum(&samples).unwrap();
    assert_eq!(audio.waveform[..6], [0.5, 0.5, 0.5, 0.0, 1.0, 0.25]);
    assert_eq!(audio.spectrum[..6], [0.0, 0.0, 0.0, 0.0, 1.0, 0.25]);

    let waveform = audio.waveform;
    let spectrum = audio.spectrum;
    assert!(audio.set_waveform(&[0.75; 127]).is_err());
    assert!(audio.set_spectrum(&[0.75; 129]).is_err());
    assert_eq!(audio.waveform, waveform);
    assert_eq!(audio.spectrum, spectrum);
}

#[test]
fn obj_resolves_relative_indices_and_fills_only_missing_normals() {
    let geometry = parse_obj(concat!(
        "v 9 9 9\n",
        "v 0 0 0\nv 0 1 0\nv 0 0 1\n",
        "vt 0 0\nvt 0 1\nvt 1 0\n",
        "vn 0 4 0\nvn 0 0 0\n",
        "f -3/-3/-2 -2/-2/-1 -1/-1 # face comment\n",
    ));
    assert_eq!(geometry.vertex_count, 3);
    assert_eq!(geometry.positions, [0., 0., 0., 0., 0., 1., 0., 1., 0.]);
    assert_eq!(geometry.uvs, [0., 0., 1., 0., 0., 1.]);
    assert_eq!(geometry.normals, [0., 1., 0., -1., 0., 0., -1., 0., 0.]);
}

#[test]
fn mesh_renderer_rejects_truncated_external_attributes_before_reading_them() {
    let mut renderer = CpuRenderer::new().unwrap();
    let source = "search render\nmeshLoader().meshRender().write(o0)\nrender(o0)\n";
    let triangles = noisemaker_cpu::catalog::effect_catalog().unwrap().effects["render/meshRender"]
        .passes
        .iter()
        .find(|pass| pass.name == "render")
        .unwrap();
    for (position_data, normal_data, attribute) in [
        (vec![0.0; 7], vec![0.0; 8], "global_mesh0_positions"),
        (vec![0.0; 8], vec![0.0; 7], "global_mesh0_normals"),
    ] {
        let options = RenderOptions {
            external_inputs: ExternalInputs {
                mesh_data: Some(MeshData {
                    position_data,
                    normal_data,
                    tex_width: 2,
                    tex_height: 1,
                    ..MeshData::default()
                }),
                ..ExternalInputs::default()
            },
            ..options()
        };
        let error = renderer.render(source, &options).unwrap_err();
        assert!(
            matches!(error, RenderError::InvalidGraph { message } if message.contains(attribute))
        );
        let draw_error = noisemaker_cpu::draw_ops::execute_draw_pass_with(
            "render/meshRender:render",
            triangles,
            &BTreeMap::new(),
            &mut BTreeMap::new(),
            options.width,
            options.height,
            &BTreeMap::new(),
            &options.external_inputs,
        )
        .unwrap_err();
        assert!(
            matches!(draw_error, RenderError::InvalidGraph { message } if message.contains("mesh triangles require"))
        );
    }
}

#[test]
fn mesh_texture_packing_preserves_present_components_and_pads_short_attributes() {
    let positions = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let packed =
        pack_mesh_data_for_textures(&positions, &[1.0, 2.0, 3.0, 4.0], &[0.25, 0.5, 0.75], 2, 2);
    assert_eq!(packed.vertex_count, 3);
    assert_eq!(
        packed.position_data,
        [
            1.0, 2.0, 3.0, 1.0, 4.0, 5.0, 6.0, 1.0, 7.0, 8.0, 9.0, 1.0, 0.0, 0.0, 0.0, 0.0
        ]
    );
    assert_eq!(
        packed.normal_data,
        [
            1.0, 2.0, 3.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0
        ]
    );
    assert_eq!(
        packed.uv_data,
        [
            0.25, 0.5, 0.0, 0.0, 0.75, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0
        ]
    );

    let truncated = pack_mesh_data_for_textures(&positions, &[], &[], 1, 1);
    assert_eq!(truncated.vertex_count, 1);
    assert_eq!(truncated.position_data, [1.0, 2.0, 3.0, 1.0]);
    assert_eq!(truncated.normal_data, [0.0; 4]);
    assert_eq!(truncated.uv_data, [0.0; 4]);
}

#[test]
fn obj_non_finite_position_and_uv_components_fall_back_to_zero() {
    let geometry = parse_obj("v 1e309 -1e309 NaN\nvt -Infinity NaN\nf 1/1 1/1 1/1");
    assert_eq!(geometry.positions, [0.; 9]);
    assert_eq!(geometry.uvs, [0.; 6]);
    assert_eq!(geometry.normals, [0., 0., 1., 0., 0., 1., 0., 0., 1.]);
}

#[test]
fn obj_degenerate_face_does_not_change_a_shared_vertex_normal() {
    let geometry = parse_obj("v 0 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 1 1");
    assert_eq!(geometry.vertex_count, 6);
    for normal in geometry.normals.chunks_exact(3) {
        assert_eq!(normal, [-1., 0., 0.]);
    }
}

#[test]
fn obj_computes_normals_when_edge_subtraction_overflows() {
    let geometry = parse_obj("v -1e308 0 0\nv 1e308 0 0\nv -1e308 1e308 0\nf 1 2 3");
    assert_eq!(geometry.normals, [0., 0., -1., 0., 0., -1., 0., 0., -1.]);
}

#[test]
fn state_parameters_match_cpu_rendering_across_calls_loops_and_grid_wrap() {
    use sha2::{Digest, Sha256};
    for (program, time, frame, expected) in [
        (
            "search synth\nshaders 1\nnoise(octaves:()=>0/frame).write(o0)\nrender(o0)",
            0.25,
            0,
            "2c893cd47b6757133987906e00c55e6dcce3c567b9df9e7f91ffecd3604cc6a6",
        ),
        (
            "search synth\nnoise(scaleX: () => 1 / frame).write(o0)\nrender(o0)",
            0.25,
            0,
            "2c893cd47b6757133987906e00c55e6dcce3c567b9df9e7f91ffecd3604cc6a6",
        ),
        (
            "search synth\nnoise(scaleX: () => Math.log(time - 0.25)).write(o0)\nrender(o0)",
            0.25,
            0,
            "2c893cd47b6757133987906e00c55e6dcce3c567b9df9e7f91ffecd3604cc6a6",
        ),
        (
            "search synth\nsolid(alpha: () => 0 / frame).write(o0)\nrender(o0)",
            0.25,
            0,
            "5341e6b2646979a70e57653007a1f310169421ec9bdd9f1a5648f75ade005af1",
        ),
        (
            "search synth\nosc2d(oscType: () => 1 / frame).write(o0)\nrender(o0)",
            0.25,
            0,
            "3bc41f02d7d92e2a0c8a7aa6ead2738d754924bcb26568df3f07e5006b1c678b",
        ),
        (
            "search synth\nseed 5\nlet octaves = () => Math.sin(time) + 2.5\nnoise(octaves:octaves,ridges:()=> frame % 2 > 0,seed:()=> seed + 1).write(o0)\nrender(o0)",
            0.25,
            3,
            "dd1f93115f9cd54f03d693a5be5317cd47e66dbf4b34ad3a34e234c2ed4e15f7",
        ),
        (
            "search synth, filter\nnoise(scaleX: time).feedback(iterationCount: () => 2.5).write(o0)\nrender(o0)",
            0.001,
            99,
            "2d41c48cbab2e31ad872bb0ee62a72d698ec703f9729da38e2845a8fad840485",
        ),
        (
            "search synth, filter, render\nsolid().loopBegin(iterationCount: () => frame).adjust(brightness: () => 0.25 + frame * 0.125 + time * 0.25 + deltaTime * 30).loopEnd().write(o0)\nrender(o0)",
            0.5,
            3,
            "169d955500f19219b8f82cf4668b8d947d6ea6e41e9661577d31d721c9065c24",
        ),
        (
            "search synth,filter\nseed 3\nnoise().palette(index:time).write(o0)\nrender(o0)",
            0.5,
            3,
            "dc12f20bf6041f2ca0faf7ffef1b8a4545f036113f21627f43ecc49cff3c70b1",
        ),
        (
            "search synth\nosc2d(oscType:time).write(o0)\nrender(o0)",
            0.5,
            0,
            "56652e14fd374cad4e658c3783f1c4ca0aed841aaf601c807024fa4cbdfecba4",
        ),
        (
            "search synth, filter\nseed 3\npart p {let k=1\nnoise(scaleX:k)}\nuse(p,k:time).write(o0)\nrender(o0)",
            0.5,
            3,
            "fa999e5f62fccc18c5607a06b0fcdb99472da13072a59d4ba6e937cf32d43d00",
        ),
        (
            "search synth,filter\nnoise(scaleX:time).feedback(iterationCount:osc(type:sine,min:0.0003,max:0.0003)).write(o0)\nrender(o0)",
            0.25,
            1,
            "dac3d73f93415876ccab995ffe663412174c66b406abeb128ce463bfef26eb2e",
        ),
        (
            "search synth,filter\nnoise(octaves: () => time * 600 - 416.5).feedback(iterationCount: 1).write(o0)\nrender(o0)",
            0.7,
            3,
            "f63f8a319aa88060de54f4b801bc93e33792bbb4b44d2d39c2c41d8111f742ca",
        ),
        (
            "search synth, points, render\nsolid().pointsEmit(iterationCount: 2,stateSize:4).attractor(speed:time).pointsRender().write(o0)\nrender(o0)",
            0.5,
            99,
            "b6516ac72c34a9a0350b285f7922b145138eebe298fe77f758fd180dc6e3677e",
        ),
        (
            "search synth\nseed 7\nnoise(_seed:3,octaves:seed,seed:()=>seed+1).write(o0)\nrender(o0)",
            0.25,
            3,
            "1b1981ef02f3daa9a3b97ce7baa1f05729a528e9e852247906c40a8e189f7fb8",
        ),
        (
            "search synth,filter\nnoise().seamless(repeat:()=>frame+0.5).write(o0)\nrender(o0)",
            0.25,
            3,
            "9c6fb3efc85082c21030a178da18f4edadd11f47ea8f03308f8af3d31d73cbdb",
        ),
    ] {
        let options = RenderOptions {
            time,
            frame,
            ..options()
        };
        let surface = CpuRenderer::new()
            .unwrap()
            .render(program, &options)
            .unwrap()
            .surface;
        assert_eq!(
            format!("{:x}", Sha256::digest(surface.to_rgba8())),
            expected,
            "{program}"
        );
    }
}

#[test]
fn state_parameter_plan_can_be_reused_with_different_frame_values() {
    let mut renderer = CpuRenderer::new().unwrap();
    let plan=noisemaker_cpu::compile_dsl("search synth, filter\nseed 5\nlet t = time\nnoise(octaves: seed, wrap: t, seed: 6).seamless(repeat: () => frame + 0.5).write(o0)\nrender(o0)","frames").unwrap();
    for (time, frame, repeat, wrap) in [
        (0.0, 3, 4, false),
        (0.5, 16_777_216, 10, true),
        (0.0, 3, 4, false),
    ] {
        let options = RenderOptions {
            time,
            frame,
            ..options()
        };
        let actual = renderer.render_plan(plan.clone(), &options).unwrap();
        let literal = format!(
            "search synth, filter\nnoise(octaves: 5, wrap: {wrap}, seed: 6).seamless(repeat: {repeat}).write(o0)\nrender(o0)"
        );
        let expected = renderer.render(&literal, &options).unwrap();
        assert_eq!(actual.surface.to_rgba8(), expected.surface.to_rgba8());
    }
}

#[test]
fn state_parameters_validate_evaluated_integers_after_rounding_and_clamping() {
    let mut renderer = CpuRenderer::new().unwrap();
    let render = |renderer: &mut CpuRenderer, args: &str| {
        renderer.render(
            &format!("search synth\nnoise({args}).write(o0)\nrender(o0)"),
            &options(),
        )
    };
    for (expression, literal) in [
        ("16777216", "8"),
        ("-16777216", "1"),
        ("7.499999999", "7"),
        (
            "Math.max(Math.floor(2.9), Math.min(Math.sqrt(9), Math.ceil(2.1)))",
            "3",
        ),
        (
            "Math.abs(-resolution[1] / 2) + Math.round(Math.cos(Math.PI)) + Math.log(1)",
            "3",
        ),
        ("resolution[0] / 2 + (time > 0)", "5"),
    ] {
        let actual = render(&mut renderer, &format!("octaves: () => {expression}")).unwrap();
        let expected = render(&mut renderer, &format!("octaves: {literal}")).unwrap();
        assert_eq!(
            actual.surface.to_rgba8(),
            expected.surface.to_rgba8(),
            "{expression}"
        );
    }
    for args in [
        "octaves: () => true",
        "octaves: () => frame > 0",
        "octaves: () => 1/0",
        "colorMode: () => 16777216",
        "octaves: () => Math.tan(0)",
        "octaves: () => unknown",
    ] {
        assert!(
            matches!(
                render(&mut renderer, args),
                Err(RenderError::InvalidParameter { .. })
            ),
            "{args}"
        );
    }
}

#[test]
fn seeded_draws_and_parts_match_the_cpu_renderer() {
    use sha2::{Digest, Sha256};
    for (program, expected) in [
        (
            "search synth,filter\nseed 5\npart edge { let a=0.5\n.tint(alpha:a,color:randColor()) }\nnoise(scaleX:rand(1,100)).use(edge,a:rand()).maybe(1){.invert()}.write(o0)\nrender(o0)",
            "77c1e263c6d3791107b1cdbfa7980319b95ef154c4e1497a45506c4a74a9ddc6",
        ),
        (
            "search synth,filter\nseed 5\nnoise(_drawOp:\"classicNoisedeck.noise\",scaleX:rand(1,100)).refract(_drawOp:\"classicNoisedeck.noise\",amount:rand()).write(o0)\nrender(o0)",
            "24044c77c941cfb01e2e1b30fc0db33c6b75871050588b9b4d1e99d13759cfca",
        ),
        (
            "search synth,mixer\nseed 3\nlet v=pick(noise(),solid())\nsolid().blendMode(blendTex:v,mix:rand()).write(o0)\nrender(o0)",
            "d4a5acede10f8c030de4834327ef82ed6feda6d7e1d9cbdb0274a85a42d861b8",
        ),
        (
            "search synth\nseed 5\nnoise(type:pick(choices(noise,type)),octaves:randInt(1,8),ridges:chance(0.5)).write(o0)\nrender(o0)",
            "ad063aa094b7fff7b0f3cf7e33304bc662653ac5fe10b2f797c657083d73c095",
        ),
    ] {
        let surface = CpuRenderer::new()
            .unwrap()
            .render(program, &options())
            .unwrap()
            .surface;
        assert_eq!(
            format!("{:x}", Sha256::digest(surface.to_rgba8())),
            expected,
            "{program}"
        );
    }
}

#[test]
fn seeded_control_flow_is_compiled_but_refused_before_execution() {
    for (control, program) in [
        ("if", "if (chance(1)) { noise().write(o0) }"),
        ("return", "noise().write(o0)\nreturn true"),
        ("continue", "continue"),
        ("break", "break"),
    ] {
        let plan =
            noisemaker_cpu::compile_dsl(&format!("search synth\nseed 5\n{program}"), "control")
                .unwrap();
        let result = CpuRenderer::new().unwrap().render_plan(plan, &options());
        assert!(
            matches!(result,Err(RenderError::ControlFlow(name)) if name==control),
            "{program}"
        );
    }
}

#[test]
fn program_seed_and_gamut_survive_render_option_overrides() {
    let mut renderer = CpuRenderer::new().unwrap();
    let mut opts = options();
    opts.seed = 11;
    for (input, expected) in [
        ("seed 5\nnoise(speed:1)", 84),
        ("noise(_seed:5, speed:1)", 61),
        ("seed 5\nnoise(speed:1,seed:7)", 7),
    ] {
        let source = format!("search synth\ngamut p3\n{input}.write(o0)");
        let reference = format!("search synth\nnoise(speed:1, seed:{expected}).write(o0)");
        let actual = renderer.render(&source, &opts).unwrap();
        let explicit = renderer.render(&reference, &opts).unwrap();
        assert_eq!(actual.gamut, Some("p3"));
        assert_eq!(explicit.gamut, None);
        assert_eq!(actual.surface.data(), explicit.surface.data(), "{input}");
    }
}

#[test]
fn animated_generators_feed_each_feedback_and_loop_step() {
    use sha2::{Digest, Sha256};
    // RGBA8 captures from the pinned CPU renderer at the same time and seed.
    for (chain, expected) in [
        (
            "feedback(iterationCount:3)",
            "0c71f48a57e603a16adf1ba2bf8380fe2ac4f27588bb223339b63d9e0f1b3b6d",
        ),
        (
            "loopBegin(iterationCount:3).invert().loopEnd()",
            "8bedd6ad80322b17f2f8f0d589380805742f10ede9cf3e2174d1dba4c7433931",
        ),
    ] {
        let mut renderer = CpuRenderer::new().unwrap();
        let source =
            format!("search synth, render, filter\nnoise(speed:1).{chain}.write(o0)\nrender(o0)");
        let surface = renderer.render(&source, &options()).unwrap().surface;
        assert_eq!(
            format!("{:x}", Sha256::digest(surface.to_rgba8())),
            expected,
            "{chain}"
        );
    }
}

#[test]
fn mesh_vector_transforms_and_degenerate_lighting_match_the_reference_cube() {
    use sha2::{Digest, Sha256};
    let mut renderer = CpuRenderer::new().unwrap();
    let options = RenderOptions {
        width: 32,
        height: 24,
        external_inputs: noisemaker_cpu::external_inputs_for_case("render/meshRender"),
        ..options()
    };
    // WebGL2 cube captures retained by the pinned CPU render-pass tests.
    for (args, expected) in [
        (
            "rotation: [22, 30, 0], scale: 0.75, zoom: 0.8",
            "d5784f469183107da7979c0d0be1f43b86e5b8deeebffa7ecbe7721677573fe9",
        ),
        (
            "offset: [0.15, 0.1, 0], translation: [-0.35, 0, 0], zoom: 0.9",
            "c84f64ac72d534124a22b78ba90097f0a4615865ef4e9fcaf522723f933d6cd3",
        ),
        (
            "lightDirection: [0, 0, 0], rimPower: 0, shininess: 0",
            "2c1abd7b77f0608be886b413ea870e39a3cd87644eb269b1ae578c633f68f5c5",
        ),
    ] {
        let source =
            format!("search render\nmeshLoader().meshRender({args}).write(o0)\nrender(o0)");
        let surface = renderer.render(&source, &options).unwrap().surface;
        assert_eq!(
            format!("{:x}", Sha256::digest(surface.to_rgba8())),
            expected,
            "{args}"
        );
    }
}

#[test]
fn renderer_repeated_mesh_renderers_keep_the_loader_mesh_and_work_with_the_loader_in_another_chain()
{
    let mut renderer = CpuRenderer::new().unwrap();
    let repeated = "search render\nmeshLoader().meshRender().meshRender().write(o0)\nrender(o0)\n";
    let flattened = "search render\nmeshLoader().meshRender().write(o1)\nread(o1).meshRender().write(o0)\nrender(o0)\n";
    let rendered = renderer
        .render(repeated, &options())
        .unwrap()
        .surface
        .to_rgba8();
    let flattened_bytes = renderer
        .render(flattened, &options())
        .unwrap()
        .surface
        .to_rgba8();
    assert_eq!(rendered, flattened_bytes, "{repeated}");
    let cross_chain = renderer
        .render(
            "search render\nmeshLoader().write(o0)\nread(o0).meshRender().meshRender().write(o1)\nrender(o1)\n",
            &options(),
        )
        .unwrap()
        .surface
        .to_rgba8();
    assert_eq!(cross_chain.len(), 8 * 8 * 4);
}

#[test]
fn renderer_chain_arguments_render_like_their_textual_expansions() {
    let mut renderer = CpuRenderer::new().unwrap();
    let pairs = [
        // A one-call chain.
        (
            "search synth, mixer\nnoise(seed: 1).blendMode(tex: solid(color: #ff0000), mode: screen).write(o0)\nrender(o0)\n",
            "search synth, mixer\nsolid(color: #ff0000).write(o1)\nnoise(seed: 1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
        ),
        // A multi-call chain.
        (
            "search synth, filter, mixer\nnoise(seed: 1).blendMode(tex: noise(seed: 2).invert(), mode: screen).write(o0)\nrender(o0)\n",
            "search synth, filter, mixer\nnoise(seed: 2).invert().write(o1)\nnoise(seed: 1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
        ),
        // Two inline arguments in one call.
        (
            "search synth, mixer\nnoise(seed: 1).alphaMask(tex: solid(color: #ff0000), baseTex: solid(color: #0000ff, alpha: 0.25)).write(o0)\nrender(o0)\n",
            "search synth, mixer\nsolid(color: #ff0000).write(o1)\nsolid(color: #0000ff, alpha: 0.25).write(o2)\nnoise(seed: 1).alphaMask(tex: read(o1), baseTex: read(o2)).write(o0)\nrender(o0)\n",
        ),
        // Positional arguments.
        (
            "search synth, mixer\nnoise(seed: 1).blendMode(solid(color: #00ff00), screen).write(o0)\nrender(o0)\n",
            "search synth, mixer\nsolid(color: #00ff00).write(o1)\nnoise(seed: 1).blendMode(read(o1), screen).write(o0)\nrender(o0)\n",
        ),
        // A chain inside a chain argument.
        (
            "search synth, filter, mixer\nnoise(seed: 1).blendMode(tex: solid(color: #ff0000).blendMode(tex: noise(seed: 3), mode: multiply), mode: screen).write(o0)\nrender(o0)\n",
            "search synth, filter, mixer\nnoise(seed: 3).write(o2)\nsolid(color: #ff0000).blendMode(tex: read(o2), mode: multiply).write(o1)\nnoise(seed: 1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
        ),
        // A partial binding called in a chain argument, and a partial that holds
        // a chain argument. A partial resolves its arguments where it is called.
        (
            "search synth, mixer\nlet red = solid(color: #ff0000)\nnoise(seed: 1).blendMode(tex: red(), mode: screen).write(o0)\nrender(o0)\n",
            "search synth, mixer\nsolid(color: #ff0000).write(o1)\nnoise(seed: 1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
        ),
        (
            "search synth, mixer\nlet tint = blendMode(tex: solid(color: #ff0000), mode: screen)\nnoise(seed: 1).tint().write(o0)\nnoise(seed: 2).tint().write(o1)\nrender(o0)\n",
            "search synth, mixer\nsolid(color: #ff0000).write(o2)\nnoise(seed: 1).blendMode(tex: read(o2), mode: screen).write(o0)\nnoise(seed: 2).blendMode(tex: read(o2), mode: screen).write(o1)\nrender(o0)\n",
        ),
        // A partial that holds an automation value.
        (
            "search synth\nlet tuned = noise(seed: 1, scaleX: osc(type: oscKind.sine, min: 0.25, max: 0.75, speed: 0))\ntuned().write(o0)\nrender(o0)\n",
            "search synth\nnoise(seed: 1, scaleX: 25.75).write(o0)\nrender(o0)\n",
        ),
        // Chain arguments of a volume generator.
        (
            "search synth, filter, synth3d, render\nheightmap3d(heightTex: solid(color: #00ff00).invert(), tex: solid(color: #ff0000), volumeSize: x16).renderLandscape3d().write(o0)\nrender(o0)\n",
            "search synth, filter, synth3d, render\nsolid(color: #00ff00).invert().write(o1)\nsolid(color: #ff0000).write(o2)\nheightmap3d(heightTex: read(o1), tex: read(o2), volumeSize: x16).renderLandscape3d().write(o0)\nrender(o0)\n",
        ),
        // A bare read() after a mid-chain write in the same statement.
        (
            "search synth, filter, mixer\nnoise(seed: 1).write(o1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
            "search synth, filter, mixer\nnoise(seed: 1).write(o1)\nread(o1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
        ),
        // A subchain can feed the mixer through an explicit write.
        (
            "search synth, filter, mixer\nnoise(seed: 2).subchain(name: \"x\") { .invert() }.write(o1)\nnoise(seed: 1).blendMode(blendTex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
            "search synth, filter, mixer\nnoise(seed: 2).invert().write(o1)\nnoise(seed: 1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n",
        ),
    ];
    for (inline, expanded) in pairs {
        let left = renderer
            .render(inline, &options())
            .unwrap()
            .surface
            .to_rgba8();
        let right = renderer
            .render(expanded, &options())
            .unwrap()
            .surface
            .to_rgba8();
        assert_eq!(left, right, "{inline}");
    }
}

#[test]
fn renderer_rejects_a_subchain_inside_a_chain_argument() {
    let source = "search synth, filter, mixer\nnoise(seed: 1).blendMode(tex: noise(seed: 2).subchain(name: \"x\") { .invert() }, mode: screen).write(o0)\nrender(o0)\n";
    let error = CpuRenderer::new()
        .unwrap()
        .render(source, &options())
        .unwrap_err();
    let RenderError::Dsl(error) = error else {
        panic!("expected a DSL error, got {error:?}");
    };
    assert_eq!(
        error.message,
        "S001: Chain for argument 'blendTex' in blendMode() may contain only effect calls"
    );
    assert_eq!((error.line, error.column), (2, 31));
}

#[test]
fn renderer_grammar_forms_render_like_their_plain_equivalents() {
    let mut renderer = CpuRenderer::new().unwrap();
    let pi_third = ((std::f64::consts::PI + 1.0) / 2.0) - (-std::f64::consts::PI);
    let pairs = [
        // Math.PI
        ("search synth\nnoise(seed: 1, scaleX: Math.PI * 4).write(o0)\nrender(o0)\n", "search synth\nnoise(seed: 1, scaleX: 12.566370614359172).write(o0)\nrender(o0)\n".to_string()),
        ("search synth\nlet tau = Math.PI * 2\nnoise(seed: 1, scaleX: tau).write(o0)\nrender(o0)\n", "search synth\nnoise(seed: 1, scaleX: 6.283185307179586).write(o0)\nrender(o0)\n".to_string()),
        ("search synth\nnoise(seed: 1, scaleX: (Math.PI + 1) / 2 - -Math.PI).write(o0)\nrender(o0)\n", format!("search synth\nnoise(seed: 1, scaleX: {pi_third}).write(o0)\nrender(o0)\n")),
        // Triple-quoted strings keep raw content: newlines and quotes included.
        ("search synth, filter\nsolid(color: #000).text(text: \"\"\"hi\"\"\").write(o0)\nrender(o0)\n", "search synth, filter\nsolid(color: #000).text(text: \"hi\").write(o0)\nrender(o0)\n".to_string()),
        ("search synth, filter\nsolid(color: #000).text(text: \"\"\"Hello\nWorld\"\"\").write(o0)\nrender(o0)\n", "search synth, filter\nsolid(color: #000).text(text: \"Hello\\nWorld\").write(o0)\nrender(o0)\n".to_string()),
        // Aliases and partials in one program.
        ("search synth\nlet pattern = noise\npattern(seed: 3).write(o0)\nrender(o0)\n", "search synth\nnoise(seed: 3).write(o0)\nrender(o0)\n".to_string()),
        ("search synth\nlet pattern = noise\npattern(10).write(o0)\nrender(o0)\n", "search synth\nnoise(10).write(o0)\nrender(o0)\n".to_string()),
        ("search synth\nlet tuned = noise(seed: 3)\nlet again = tuned\nagain(scaleX: 20).write(o0)\nrender(o0)\n", "search synth\nnoise(seed: 3, scaleX: 20).write(o0)\nrender(o0)\n".to_string()),
        ("search synth, filter\nlet fx = invert\nnoise(seed: 1).fx().write(o0)\nrender(o0)\n", "search synth, filter\nnoise(seed: 1).invert().write(o0)\nrender(o0)\n".to_string()),
        // write3d / read3d.
        ("search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).write3d(vol0, geo0)\nread3d(vol0, geo0).render3d().write(o0)\nrender(o0)\n", "search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).render3d().write(o0)\nrender(o0)\n".to_string()),
        ("search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).write3d(vol1, geo1).render3d().write(o0)\nrender(o0)\n", "search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).render3d().write(o0)\nrender(o0)\n".to_string()),
        ("search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).write3d(vol0, geo0)\nread3d(tex3d: vol0, geo: geo0).render3d().write(o0)\nrender(o0)\n", "search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).render3d().write(o0)\nrender(o0)\n".to_string()),
        // from().
        ("search synth, filter\nfrom(classicNoisedeck, fractal(zoomAmt: 3)).write(o0)\nrender(o0)\n", "search classicNoisedeck\nfractal(zoomAmt: 3).write(o0)\nrender(o0)\n".to_string()),
        ("search synth\nnoise(seed: 1).from(filter, invert()).write(o0)\nrender(o0)\n", "search synth, filter\nnoise(seed: 1).invert().write(o0)\nrender(o0)\n".to_string()),
        ("search synth, mixer\nnoise(seed: 1).blendMode(tex: from(synth, solid(color: #ff0000)), mode: screen).write(o0)\nrender(o0)\n", "search synth, mixer\nsolid(color: #ff0000).write(o1)\nnoise(seed: 1).blendMode(tex: read(o1), mode: screen).write(o0)\nrender(o0)\n".to_string()),
        ("search synth, filter\nlet n = from(classicNoisedeck, fractal(zoomAmt: 3))\nn().write(o0)\nrender(o0)\n", "search classicNoisedeck\nfractal(zoomAmt: 3).write(o0)\nrender(o0)\n".to_string()),
    ];
    let mut opts = options();
    opts.external_textures.insert(
        "textTex".into(),
        noisemaker_cpu::Surface::new(1, 1).unwrap(),
    );
    for (form, plain) in pairs {
        let left = renderer.render(form, &opts).unwrap().surface.to_rgba8();
        let right = renderer.render(&plain, &opts).unwrap().surface.to_rgba8();
        assert_eq!(left, right, "{form}");
    }
}

#[test]
fn renderer_text_textures_render_like_their_explicit_wiring() {
    let mut renderer = CpuRenderer::new().unwrap();
    let mut opts = options();
    opts.external_textures.insert(
        "textTex".into(),
        noisemaker_cpu::Surface::new(1, 1).unwrap(),
    );
    let inline = "search synth, filter\nsolid(color: #000).text(text: \"\"\"ok\"\"\").write(o0)\nrender(o0)\n";
    let wired =
        "search synth, filter\nsolid(color: #000).text(text: \"ok\").write(o0)\nrender(o0)\n";
    let left = renderer.render(inline, &opts).unwrap().surface.to_rgba8();
    let right = renderer.render(wired, &opts).unwrap().surface.to_rgba8();
    assert_eq!(left, right);
}

#[test]
fn renderer_float_choice_names_render_like_their_numeric_values() {
    let mut renderer = CpuRenderer::new().unwrap();
    let pairs = [
        (
            "search filter, synth\nnoise(seed: 1, ridges: true).palette(rotation: fwd).write(o0)\nrender(o0)\n",
            "search filter, synth\nnoise(seed: 1, ridges: true).palette(rotation: 1).write(o0)\nrender(o0)\n",
        ),
        (
            "search filter, synth\nnoise(seed: 1, ridges: true).palette(rotation: back).write(o0)\nrender(o0)\n",
            "search filter, synth\nnoise(seed: 1, ridges: true).palette(rotation: -1).write(o0)\nrender(o0)\n",
        ),
        (
            "search filter, synth\nnoise(seed: 1, ridges: true, colorMode: mono).historicPalette(rotation: fwd).write(o0)\nrender(o0)\n",
            "search filter, synth\nnoise(seed: 1, ridges: true, colorMode: mono).historicPalette(rotation: 1).write(o0)\nrender(o0)\n",
        ),
        (
            "search filter, synth\nnoise(seed: 1).tetraColorArray(smoothness: 0, rotation: back).write(o0)\nrender(o0)\n",
            "search filter, synth\nnoise(seed: 1).tetraColorArray(smoothness: 0, rotation: -1).write(o0)\nrender(o0)\n",
        ),
        (
            "search filter, synth\nnoise(seed: 1).tetraCosine(rotation: back).write(o0)\nrender(o0)\n",
            "search filter, synth\nnoise(seed: 1).tetraCosine(rotation: -1).write(o0)\nrender(o0)\n",
        ),
        (
            "search synth3d, filter3d, render\nnoise3d(seed: 3, volumeSize: 8).palette3d(rotation: fwd).render3d().write(o0)\nrender(o0)\n",
            "search synth3d, filter3d, render\nnoise3d(seed: 3, volumeSize: 8).palette3d(rotation: 1).render3d().write(o0)\nrender(o0)\n",
        ),
    ];
    for (named, numeric) in pairs {
        let left = renderer
            .render(named, &options())
            .unwrap()
            .surface
            .to_rgba8();
        let right = renderer
            .render(numeric, &options())
            .unwrap()
            .surface
            .to_rgba8();
        assert_eq!(left, right, "{named}");
    }
}
use std::collections::BTreeMap;

#[test]
fn renderer_preserves_pixels_for_none_writes_and_empty_mixer_inputs() {
    let mut renderer = CpuRenderer::new().unwrap();
    let mut pixels = |source: &str| {
        renderer
            .render(source, &options())
            .unwrap()
            .surface
            .to_rgba8()
    };
    let red = pixels("search synth\nsolid(color: #ff0000).write(o0)");
    assert_eq!(
        pixels("search synth\nsolid(color: #ff0000).write(none)"),
        red
    );
    let program = |arg: &str| {
        format!(
            "search synth, filter, mixer\npart p {{ .invert() }}\nnoise(seed: 1).blendMode({arg}).write(o0)"
        )
    };
    let expected = pixels(&program("blendTex: none"));
    assert!(expected.chunks_exact(4).any(|p| p[..3] != [0, 0, 0]));
    assert_eq!(
        pixels(
            "search synth, filter, mixer\npart p { .invert() }\nlet u = use(p)\nnoise(seed: 1).blendMode(blendTex: u).write(o0)"
        ),
        expected
    );
    for arg in ["blendTex: osc()", "use(p)"] {
        assert_eq!(pixels(&program(arg)), expected, "{arg}");
    }
}

#[test]
fn renderer_preserves_pixels_for_default_height_textures() {
    let mut renderer = CpuRenderer::new().unwrap();
    let mut pixels = |source: &str| {
        renderer
            .render(source, &options())
            .unwrap()
            .surface
            .to_rgba8()
    };
    let program = |arg: &str| {
        format!(
            "search synth, filter, mixer\npart p {{ .invert() }}\nnoise(seed: 1).{arg}.write(o0)"
        )
    };
    let lighting = pixels(&program("lighting()"));
    assert_eq!(pixels(&program("lighting(heightTex: osc())")), lighting);
    let parallax = pixels(&program("parallax()"));
    assert_eq!(pixels(&program("parallax(heightTex: use(p))")), parallax);
}

#[test]
fn lighting_explicit_height_tex() {
    // `heightTex: read(o1)` must survive compilation as a surface binding on the
    // lighting step itself, and the renderer must sample that surface. The
    // default `heightTex` is the chain input, so the two renders must differ.
    use noisemaker_cpu::{RenderStep, SurfaceBinding, compile_dsl};

    let mut renderer = CpuRenderer::new().unwrap();
    let explicit_source = "search synth, filter\n\
         noise(seed: 9).write(o1)\n\
         noise().lighting(heightTex: read(o1)).write(o0)";
    let plan = compile_dsl(explicit_source, "<test>").unwrap();
    let binding = plan
        .chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .find_map(|step| match step {
            RenderStep::Effect {
                effect_id,
                surface_params,
                ..
            } if effect_id == "filter/lighting" => surface_params.get("heightTex"),
            _ => None,
        })
        .expect("lighting step carries a heightTex binding");
    assert_eq!(binding, &SurfaceBinding::Surface("o1".to_string()));

    let explicit = renderer.render_plan(plan, &options()).unwrap();
    let default = renderer
        .render(
            "search synth, filter\n\
             noise(seed: 9).write(o1)\n\
             noise().lighting().write(o0)",
            &options(),
        )
        .unwrap();
    assert_ne!(
        explicit.surface.to_rgba8(),
        default.surface.to_rgba8(),
        "an explicit heightTex surface must change lighting output"
    );
}
