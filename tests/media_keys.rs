use std::collections::BTreeMap;

use noisemaker_cpu::{
    CpuRenderer, ElementKey, MediaStep, RenderError, RenderOptions, RenderStep, Surface,
    compile_dsl, render_effect,
};

fn solid_surface(width: u32, height: u32, rgba: [u8; 4]) -> Surface {
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        bytes.extend_from_slice(&rgba);
    }
    Surface::from_rgba8(width, height, &bytes).expect("valid solid surface")
}

fn render_opts(
    width: u32,
    height: u32,
    external_textures: BTreeMap<String, Surface>,
) -> RenderOptions {
    RenderOptions {
        width,
        height,
        external_textures,
        ..RenderOptions::default()
    }
}

#[test]
fn keyed_media_keeps_texture_id_across_edits_and_resolves_external_texture() {
    let source_a = "search synth, filter\nmedia(_id: \"photo\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let source_b = "search synth, filter\nnoise().write(o1)\nmedia(_id: \"photo\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let plan_a = compile_dsl(source_a, "<test>").expect("compile source_a");
    let plan_b = compile_dsl(source_b, "<test>").expect("compile source_b");

    let expected_key = ElementKey {
        op: "synth.media".into(),
        key: "id_photo@synth.media".into(),
        media_texture_id: Some("id_photo@synth.media_imageTex".into()),
    };
    assert_eq!(plan_a.element_keys.get("photo"), Some(&expected_key));
    assert_eq!(plan_b.element_keys.get("photo"), Some(&expected_key));

    assert_eq!(
        plan_a.media_steps,
        vec![MediaStep {
            step_index: 0,
            op: "synth.media".into(),
            texture_id: "id_photo@synth.media_imageTex".into(),
            external_texture: "imageTex".into(),
            state_key: Some("id_photo@synth.media".into()),
            id: Some("photo".into()),
        }]
    );
    assert_eq!(
        plan_b.media_steps,
        vec![MediaStep {
            step_index: 2,
            op: "synth.media".into(),
            texture_id: "id_photo@synth.media_imageTex".into(),
            external_texture: "imageTex".into(),
            state_key: Some("id_photo@synth.media".into()),
            id: Some("photo".into()),
        }]
    );

    let RenderStep::Effect {
        step_index: step_a_index,
        state_key: step_a_key,
        media_texture_id: step_a_media,
        ..
    } = &plan_a.chains[0].steps[0]
    else {
        panic!("expected effect step in plan_a");
    };
    assert_eq!(*step_a_index, Some(0));
    assert_eq!(step_a_key.as_deref(), Some("id_photo@synth.media"));
    assert_eq!(
        step_a_media.as_deref(),
        Some("id_photo@synth.media_imageTex")
    );

    let RenderStep::Effect {
        step_index: step_b_index,
        state_key: step_b_key,
        media_texture_id: step_b_media,
        ..
    } = &plan_b.chains[1].steps[0]
    else {
        panic!("expected effect step in plan_b");
    };
    assert_eq!(*step_b_index, Some(2));
    assert_eq!(step_b_key.as_deref(), Some("id_photo@synth.media"));
    assert_eq!(
        step_b_media.as_deref(),
        Some("id_photo@synth.media_imageTex")
    );

    let mut renderer = CpuRenderer::new().expect("renderer");
    let red = solid_surface(1, 1, [255, 0, 0, 255]);
    let blue = solid_surface(1, 1, [0, 0, 255, 255]);
    let keyed_opts = render_opts(
        1,
        1,
        BTreeMap::from([
            ("id_photo@synth.media_imageTex".into(), red),
            ("imageTex".into(), blue.clone()),
        ]),
    );
    assert_eq!(
        renderer
            .render(source_a, &keyed_opts)
            .expect("render source_a")
            .surface
            .to_rgba8(),
        vec![255, 0, 0, 255]
    );
    assert_eq!(
        renderer
            .render(source_b, &keyed_opts)
            .expect("render source_b")
            .surface
            .to_rgba8(),
        vec![255, 0, 0, 255]
    );

    let bare_opts = render_opts(1, 1, BTreeMap::from([("imageTex".into(), blue)]));
    assert_eq!(
        renderer
            .render(source_a, &bare_opts)
            .expect("render source_a with bare imageTex")
            .surface
            .to_rgba8(),
        vec![0, 0, 255, 255]
    );
}

#[test]
fn positional_media_bindings_count_reads_and_writes_in_step_order() {
    let source = "search synth, filter\nnoise().write(o1)\nread(o1).invert().write(o2)\nmedia(imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "<test>").expect("compile positional source");
    assert_eq!(
        plan.media_steps,
        vec![MediaStep {
            step_index: 5,
            op: "synth.media".into(),
            texture_id: "imageTex_step_5".into(),
            external_texture: "imageTex".into(),
            state_key: None,
            id: None,
        }]
    );

    let mut renderer = CpuRenderer::new().expect("renderer");
    let opts = render_opts(
        1,
        1,
        BTreeMap::from([
            (
                "imageTex_step_5".into(),
                solid_surface(1, 1, [255, 0, 0, 255]),
            ),
            ("imageTex".into(), solid_surface(1, 1, [0, 0, 255, 255])),
        ]),
    );
    assert_eq!(
        renderer
            .render(source, &opts)
            .expect("render positional media")
            .surface
            .to_rgba8(),
        vec![255, 0, 0, 255]
    );

    // Inline chain steps are indexed before their enclosing effect step.
    let inline_source = "search synth, mixer\nsolid(color: #000000).blendMode(blendTex: media(imageSize: vec2(1, 1)), mode: mix, mix: 100).write(o0)\nrender(o0)\n";
    let inline_plan = compile_dsl(inline_source, "<test>").expect("compile inline media");
    assert_eq!(
        inline_plan.media_steps,
        vec![MediaStep {
            step_index: 1,
            op: "synth.media".into(),
            texture_id: "imageTex_step_1".into(),
            external_texture: "imageTex".into(),
            state_key: None,
            id: None,
        }]
    );
    let inline_opts = render_opts(
        1,
        1,
        BTreeMap::from([
            (
                "imageTex_step_1".into(),
                solid_surface(1, 1, [0, 255, 0, 255]),
            ),
            ("imageTex".into(), solid_surface(1, 1, [0, 0, 255, 255])),
        ]),
    );
    assert_eq!(
        renderer
            .render(inline_source, &inline_opts)
            .expect("render inline media")
            .surface
            .to_rgba8(),
        vec![0, 255, 0, 255]
    );
}

#[test]
fn two_keyed_media_elements_render_distinct_images_matching_cpu_oracle() {
    let source = "search synth, mixer\nmedia(_id: \"left\", imageSize: vec2(4, 4)).write(o1)\nmedia(_id: \"right\", imageSize: vec2(4, 4)).blendMode(blendTex: read(o1), mode: mix, mix: 0.5).write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "<test>").expect("compile dual keyed media");
    assert_eq!(
        plan.media_steps,
        vec![
            MediaStep {
                step_index: 0,
                op: "synth.media".into(),
                texture_id: "id_left@synth.media_imageTex".into(),
                external_texture: "imageTex".into(),
                state_key: Some("id_left@synth.media".into()),
                id: Some("left".into()),
            },
            MediaStep {
                step_index: 2,
                op: "synth.media".into(),
                texture_id: "id_right@synth.media_imageTex".into(),
                external_texture: "imageTex".into(),
                state_key: Some("id_right@synth.media".into()),
                id: Some("right".into()),
            },
        ]
    );

    let mut left_bytes = vec![0u8; 4 * 4 * 4];
    let mut right_bytes = vec![0u8; 4 * 4 * 4];
    for y in 0..4usize {
        for x in 0..4usize {
            let i = (y * 4 + x) * 4;
            left_bytes[i] = (20 + x * 60) as u8;
            left_bytes[i + 1] = (10 + y * 30) as u8;
            left_bytes[i + 2] = 40;
            left_bytes[i + 3] = 255;
            right_bytes[i] = 15;
            right_bytes[i + 1] = (200 - x * 40) as u8;
            right_bytes[i + 2] = (50 + y * 50) as u8;
            right_bytes[i + 3] = 255;
        }
    }

    let opts = render_opts(
        4,
        4,
        BTreeMap::from([
            (
                "id_left@synth.media_imageTex".into(),
                Surface::from_rgba8(4, 4, &left_bytes).expect("left surface"),
            ),
            (
                "id_right@synth.media_imageTex".into(),
                Surface::from_rgba8(4, 4, &right_bytes).expect("right surface"),
            ),
        ]),
    );

    // Output captured from pinned noisemaker-for-cpu a9f7c28d56602283f58478a8a6b8c2fafb61dd0c.
    let oracle_expected: Vec<u8> = vec![
        18, 150, 120, 255, 48, 130, 120, 255, 78, 110, 120, 255, 108, 90, 120, 255, 18, 135, 95,
        255, 48, 115, 95, 255, 78, 95, 95, 255, 108, 75, 95, 255, 18, 120, 70, 255, 48, 100, 70,
        255, 78, 80, 70, 255, 108, 60, 70, 255, 18, 104, 45, 255, 48, 85, 45, 255, 78, 65, 45, 255,
        108, 45, 45, 255,
    ];

    let mut renderer = CpuRenderer::new().expect("renderer");
    assert_eq!(
        renderer
            .render(source, &opts)
            .expect("render dual keyed media")
            .surface
            .to_rgba8(),
        oracle_expected
    );

    let select_left = "search synth, mixer\nmedia(_id: \"left\", imageSize: vec2(4, 4)).write(o1)\nmedia(_id: \"right\", imageSize: vec2(4, 4)).blendMode(blendTex: read(o1), mode: mix, mix: 100).write(o0)\nrender(o0)\n";
    let select_right = "search synth, mixer\nmedia(_id: \"left\", imageSize: vec2(4, 4)).write(o1)\nmedia(_id: \"right\", imageSize: vec2(4, 4)).blendMode(blendTex: read(o1), mode: mix, mix: -100).write(o0)\nrender(o0)\n";
    let rendered_left = renderer
        .render(select_left, &opts)
        .expect("render left")
        .surface
        .to_rgba8();
    let rendered_right = renderer
        .render(select_right, &opts)
        .expect("render right")
        .surface
        .to_rgba8();
    let solo_left = renderer
        .render(
            "search synth\nmedia(_id: \"left\", imageSize: vec2(4, 4)).write(o0)\nrender(o0)\n",
            &opts,
        )
        .expect("render solo left")
        .surface
        .to_rgba8();
    let solo_right = renderer
        .render(
            "search synth\nmedia(_id: \"right\", imageSize: vec2(4, 4)).write(o0)\nrender(o0)\n",
            &opts,
        )
        .expect("render solo right")
        .surface
        .to_rgba8();
    assert_eq!(rendered_left, solo_left);
    assert_eq!(rendered_right, solo_right);
    assert_ne!(rendered_left, rendered_right);
    assert_ne!(rendered_left, oracle_expected);
    assert_ne!(rendered_right, oracle_expected);
}

#[test]
fn external_texture_lookup_precedence_covers_every_level() {
    let mut renderer = CpuRenderer::new().expect("renderer");
    let source =
        "search synth\nmedia(_id: \"photo\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";

    let c1 = [255, 0, 0, 255];
    let c2 = [0, 255, 0, 255];
    let c3 = [0, 0, 255, 255];
    let c4 = [255, 255, 0, 255];

    // Precedence level: media_texture_id wins over state_key, step_index, and bare name.
    {
        let mut plan = compile_dsl(source, "<test>").expect("compile");
        if let RenderStep::Effect {
            media_texture_id, ..
        } = &mut plan.chains[0].steps[0]
        {
            *media_texture_id = Some("custom_media_override".into());
        }
        let opts = render_opts(
            1,
            1,
            BTreeMap::from([
                ("custom_media_override".into(), solid_surface(1, 1, c1)),
                (
                    "id_photo@synth.media_imageTex".into(),
                    solid_surface(1, 1, c2),
                ),
                ("imageTex_step_0".into(), solid_surface(1, 1, c3)),
                ("imageTex".into(), solid_surface(1, 1, c4)),
            ]),
        );
        assert_eq!(
            renderer
                .render_plan(plan, &opts)
                .expect("render media_texture_id")
                .surface
                .to_rgba8(),
            c1
        );
    }

    // Precedence level: <stateKey>_<externalTexture> wins over step_index and bare name.
    {
        let mut plan = compile_dsl(source, "<test>").expect("compile");
        if let RenderStep::Effect {
            media_texture_id, ..
        } = &mut plan.chains[0].steps[0]
        {
            *media_texture_id = None;
        }
        let opts = render_opts(
            1,
            1,
            BTreeMap::from([
                (
                    "id_photo@synth.media_imageTex".into(),
                    solid_surface(1, 1, c2),
                ),
                ("imageTex_step_0".into(), solid_surface(1, 1, c3)),
                ("imageTex".into(), solid_surface(1, 1, c4)),
            ]),
        );
        assert_eq!(
            renderer
                .render_plan(plan.clone(), &opts)
                .expect("render state_key")
                .surface
                .to_rgba8(),
            c2
        );

        // An unbound media_texture_id falls through cleanly to <stateKey>_<externalTexture>.
        if let RenderStep::Effect {
            media_texture_id, ..
        } = &mut plan.chains[0].steps[0]
        {
            *media_texture_id = Some("unbound_media_override".into());
        }
        assert_eq!(
            renderer
                .render_plan(plan, &opts)
                .expect("render state_key fallthrough")
                .surface
                .to_rgba8(),
            c2
        );
    }

    // Precedence level: <externalTexture>_step_<stepIndex> wins over bare name.
    {
        let mut plan = compile_dsl(source, "<test>").expect("compile");
        if let RenderStep::Effect {
            media_texture_id,
            state_key,
            ..
        } = &mut plan.chains[0].steps[0]
        {
            *media_texture_id = None;
            *state_key = None;
        }
        let opts = render_opts(
            1,
            1,
            BTreeMap::from([
                ("imageTex_step_0".into(), solid_surface(1, 1, c3)),
                ("imageTex".into(), solid_surface(1, 1, c4)),
            ]),
        );
        assert_eq!(
            renderer
                .render_plan(plan.clone(), &opts)
                .expect("render step_index")
                .surface
                .to_rgba8(),
            c3
        );

        // An unbound state_key falls through cleanly to <externalTexture>_step_<stepIndex>.
        if let RenderStep::Effect { state_key, .. } = &mut plan.chains[0].steps[0] {
            *state_key = Some("id_unbound@synth.media".into());
        }
        assert_eq!(
            renderer
                .render_plan(plan, &opts)
                .expect("render step_index fallthrough")
                .surface
                .to_rgba8(),
            c3
        );
    }

    // Precedence level: bare <externalTexture> binds when no more specific key matches.
    {
        let plan = compile_dsl(source, "<test>").expect("compile");
        let opts = render_opts(
            1,
            1,
            BTreeMap::from([("imageTex".into(), solid_surface(1, 1, c4))]),
        );
        assert_eq!(
            renderer
                .render_plan(plan, &opts)
                .expect("render bare externalTexture")
                .surface
                .to_rgba8(),
            c4
        );
    }
}

#[test]
fn bare_image_tex_reaches_every_media_step() {
    let source = "search synth, mixer\nmedia(_id: \"first\", imageSize: vec2(2, 2)).write(o1)\nmedia(imageSize: vec2(2, 2)).blendMode(blendTex: read(o1), mode: mix, mix: 0.5).write(o0)\nrender(o0)\n";
    let mut renderer = CpuRenderer::new().expect("renderer");
    let teal = [0, 128, 128, 255];
    let opts = render_opts(
        2,
        2,
        BTreeMap::from([("imageTex".into(), solid_surface(2, 2, teal))]),
    );
    let rendered = renderer
        .render(source, &opts)
        .expect("render with bare imageTex")
        .surface
        .to_rgba8();
    assert_eq!(&rendered[..4], &teal);
}

#[test]
fn missing_external_texture_raises_error() {
    let mut renderer = CpuRenderer::new().expect("renderer");
    let media_source =
        "search synth\nmedia(_id: \"photo\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let empty_opts = render_opts(1, 1, BTreeMap::new());
    let err = renderer
        .render(media_source, &empty_opts)
        .expect_err("missing imageTex must fail");
    assert!(
        matches!(
            err,
            RenderError::MissingExternalTexture {
                ref effect_id,
                ref texture
            } if effect_id == "synth/media" && texture == "imageTex"
        ),
        "unexpected error: {err:?}"
    );

    // A binding for a different element key must not satisfy this step.
    let unrelated_opts = render_opts(
        1,
        1,
        BTreeMap::from([(
            "id_other@synth.media_imageTex".into(),
            solid_surface(1, 1, [255, 0, 0, 255]),
        )]),
    );
    let err = renderer
        .render(media_source, &unrelated_opts)
        .expect_err("unrelated media key must fail");
    assert!(
        matches!(
            err,
            RenderError::MissingExternalTexture {
                ref effect_id,
                ref texture
            } if effect_id == "synth/media" && texture == "imageTex"
        ),
        "unexpected error: {err:?}"
    );

    let text_source =
        "search synth, filter\nsolid(color: #000000).text(_id: \"label\").write(o0)\nrender(o0)\n";
    let err = renderer
        .render(text_source, &empty_opts)
        .expect_err("missing textTex must fail");
    assert!(
        matches!(
            err,
            RenderError::MissingExternalTexture {
                ref effect_id,
                ref texture
            } if effect_id == "filter/text" && texture == "textTex"
        ),
        "unexpected error: {err:?}"
    );

    let direct_media = render_effect(
        "synth/media",
        &BTreeMap::new(),
        &BTreeMap::new(),
        &empty_opts,
    )
    .expect_err("direct render_effect without imageTex must fail");
    assert!(matches!(
        direct_media,
        RenderError::MissingExternalTexture {
            ref effect_id,
            ref texture
        } if effect_id == "synth/media" && texture == "imageTex"
    ));

    let direct_text = render_effect(
        "filter/text",
        &BTreeMap::new(),
        &BTreeMap::from([("inputTex".into(), solid_surface(1, 1, [0, 0, 0, 255]))]),
        &empty_opts,
    )
    .expect_err("direct render_effect without textTex must fail");
    assert!(matches!(
        direct_text,
        RenderError::MissingExternalTexture {
            ref effect_id,
            ref texture
        } if effect_id == "filter/text" && texture == "textTex"
    ));
}

#[test]
fn scoped_part_duplicate_id_text_and_iterated_group_keyed_media() {
    // Elements inside a part use their enclosing use path in element_keys and media_steps.
    let part_source = "search synth, mixer\npart slot {\n  media(_id: \"photo\", imageSize: vec2(1, 1)).write(o1)\n}\nuse(slot, _id: \"left\")\nread(o1).write(o2)\nuse(slot, _id: \"right\")\nread(o1).blendMode(blendTex: read(o2), mode: mix, mix: 0).write(o0)\nrender(o0)\n";
    let part_plan = compile_dsl(part_source, "<test>").expect("compile part media");
    assert_eq!(part_plan.media_steps.len(), 2);
    assert_eq!(
        part_plan.media_steps[0].texture_id,
        "id_left/photo@synth.media_imageTex"
    );
    assert_eq!(part_plan.media_steps[0].id.as_deref(), Some("left/photo"));
    assert_eq!(
        part_plan.media_steps[1].texture_id,
        "id_right/photo@synth.media_imageTex"
    );
    assert_eq!(part_plan.media_steps[1].id.as_deref(), Some("right/photo"));
    assert_eq!(
        part_plan
            .element_keys
            .get("left/photo")
            .and_then(|k| k.media_texture_id.as_deref()),
        Some("id_left/photo@synth.media_imageTex")
    );
    assert_eq!(
        part_plan
            .element_keys
            .get("right/photo")
            .and_then(|k| k.media_texture_id.as_deref()),
        Some("id_right/photo@synth.media_imageTex")
    );

    let mut renderer = CpuRenderer::new().expect("renderer");
    let part_opts = render_opts(
        1,
        1,
        BTreeMap::from([
            (
                "id_left/photo@synth.media_imageTex".into(),
                solid_surface(1, 1, [200, 0, 0, 255]),
            ),
            (
                "id_right/photo@synth.media_imageTex".into(),
                solid_surface(1, 1, [0, 0, 200, 255]),
            ),
        ]),
    );
    assert_eq!(
        renderer
            .render(part_source, &part_opts)
            .expect("render part media")
            .surface
            .to_rgba8(),
        vec![100, 0, 100, 255]
    );

    // Duplicate _id emits S010 and falls back to positional step textureId.
    let dup_source = "search synth\nmedia(_id: \"dup\", imageSize: vec2(1, 1)).write(o1)\nmedia(_id: \"dup\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let dup_plan = compile_dsl(dup_source, "<test>").expect("compile duplicate media");
    assert!(dup_plan.diagnostics.iter().any(|d| d.code == "S010"));
    assert_eq!(dup_plan.media_steps.len(), 2);
    assert_eq!(
        dup_plan.media_steps[0].texture_id,
        "id_dup@synth.media_imageTex"
    );
    assert_eq!(dup_plan.media_steps[1].texture_id, "imageTex_step_2");
    assert_eq!(dup_plan.media_steps[1].state_key, None);
    assert_eq!(dup_plan.media_steps[1].id, None);

    // Keyed filter/text binds <stateKey>_textTex ahead of bare textTex.
    let text_source =
        "search synth, filter\nsolid(color: #000000).text(_id: \"lbl\").write(o0)\nrender(o0)\n";
    let text_plan = compile_dsl(text_source, "<test>").expect("compile keyed text");
    assert_eq!(
        text_plan.media_steps,
        vec![MediaStep {
            step_index: 1,
            op: "filter.text".into(),
            texture_id: "id_lbl@filter.text_textTex".into(),
            external_texture: "textTex".into(),
            state_key: Some("id_lbl@filter.text".into()),
            id: Some("lbl".into()),
        }]
    );
    let text_opts = render_opts(
        2,
        2,
        BTreeMap::from([
            (
                "id_lbl@filter.text_textTex".into(),
                solid_surface(2, 2, [0, 255, 0, 255]),
            ),
            ("textTex".into(), solid_surface(2, 2, [255, 0, 0, 255])),
        ]),
    );
    assert_eq!(
        &renderer
            .render(text_source, &text_opts)
            .expect("render keyed text")
            .surface
            .to_rgba8()[..4],
        &[0, 255, 0, 255]
    );

    // Keyed media inside an iterated loop group resolves its keyed texture.
    let loop_source = "search synth, render\nmedia(_id: \"loop_img\", imageSize: vec2(1, 1)).loopBegin(iterationCount: 2).loopEnd().write(o0)\nrender(o0)\n";
    let loop_opts = render_opts(
        1,
        1,
        BTreeMap::from([
            (
                "id_loop_img@synth.media_imageTex".into(),
                solid_surface(1, 1, [0, 200, 50, 255]),
            ),
            ("imageTex".into(), solid_surface(1, 1, [255, 0, 0, 255])),
        ]),
    );
    assert_eq!(
        renderer
            .render(loop_source, &loop_opts)
            .expect("render looped keyed media")
            .surface
            .to_rgba8(),
        vec![0, 200, 50, 255]
    );
}

// Media texture ids must be a one-to-one function of the element label: two
// labelled media never share a texture id (so their external surfaces cannot
// collide), a reorder permutes the ids without renaming either, and an
// unlabelled media keeps the positional `imageTex_step_<n>` id, which can never
// equal a labelled `id_..._imageTex` id.
#[test]
fn media_texture_ids_are_unique_and_labelled_ids_survive_reorder() {
    let left_first = "search synth\nmedia(_id: \"left\", imageSize: vec2(1, 1)).write(o1)\nmedia(_id: \"right\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let right_first = "search synth\nmedia(_id: \"right\", imageSize: vec2(1, 1)).write(o0)\nmedia(_id: \"left\", imageSize: vec2(1, 1)).write(o1)\nrender(o1)\n";

    let plans = [left_first, right_first].map(|source| {
        let plan = compile_dsl(source, "<test>").expect("compile reordered media");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        plan
    });
    for plan in &plans {
        assert_eq!(plan.media_steps.len(), 2);
        let left = &plan
            .media_steps
            .iter()
            .find(|s| s.id.as_deref() == Some("left"))
            .expect("left step");
        let right = &plan
            .media_steps
            .iter()
            .find(|s| s.id.as_deref() == Some("right"))
            .expect("right step");
        assert_eq!(left.texture_id, "id_left@synth.media_imageTex");
        assert_eq!(right.texture_id, "id_right@synth.media_imageTex");
        assert_eq!(left.state_key.as_deref(), Some("id_left@synth.media"));
        assert_eq!(right.state_key.as_deref(), Some("id_right@synth.media"));
        assert_ne!(
            left.texture_id, right.texture_id,
            "labelled media must not share a texture id"
        );
        assert_ne!(
            left.state_key, right.state_key,
            "labelled media must not share a state key"
        );
        // element_keys and media_steps agree on the labelled texture id.
        assert_eq!(
            plan.element_keys
                .get("left")
                .and_then(|k| k.media_texture_id.as_deref()),
            Some(left.texture_id.as_str())
        );
    }
    // The reorder really happened: only the physical step index moved.
    assert_eq!(plans[0].media_steps[0].id.as_deref(), Some("left"));
    assert_eq!(plans[1].media_steps[0].id.as_deref(), Some("right"));
    // Both sources occupy the same physical slots; only which label sits at
    // each slot changed, so the stable ids above are not a positional artefact.
    let slots = |plan: &noisemaker_cpu::RenderPlan| -> Vec<usize> {
        plan.media_steps.iter().map(|s| s.step_index).collect()
    };
    assert_eq!(slots(&plans[0]), slots(&plans[1]));

    // A labelled media and an unlabelled one never collide, and the unlabelled
    // id tracks the step index instead of the label.
    let mixed = "search synth\nnoise().write(o1)\nmedia(imageSize: vec2(1, 1)).write(o2)\nmedia(_id: \"photo\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let shifted = "search synth\nnoise(seed: 2).write(o1)\nnoise().write(o1)\nmedia(imageSize: vec2(1, 1)).write(o2)\nmedia(_id: \"photo\", imageSize: vec2(1, 1)).write(o0)\nrender(o0)\n";
    let mixed_plan = compile_dsl(mixed, "<test>").expect("compile mixed media");
    let shifted_plan = compile_dsl(shifted, "<test>").expect("compile shifted media");
    for plan in [&mixed_plan, &shifted_plan] {
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        let anonymous = &plan.media_steps[0];
        let labelled = &plan.media_steps[1];
        assert_eq!(anonymous.id, None, "unlabelled media carries no label");
        assert_eq!(anonymous.state_key, None, "unlabelled media carries no key");
        assert_eq!(
            anonymous.texture_id,
            format!("imageTex_step_{}", anonymous.step_index)
        );
        assert_eq!(labelled.texture_id, "id_photo@synth.media_imageTex");
        assert_ne!(anonymous.texture_id, labelled.texture_id);
    }
    assert_ne!(
        mixed_plan.media_steps[0].texture_id, shifted_plan.media_steps[0].texture_id,
        "an inserted step must move the positional id"
    );
    assert_eq!(
        mixed_plan.media_steps[1].texture_id, shifted_plan.media_steps[1].texture_id,
        "inserted steps must not rename a labelled media"
    );
}
