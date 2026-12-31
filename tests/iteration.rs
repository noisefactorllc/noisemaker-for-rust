use noisemaker_cpu::{
    CpuRenderer, ITERATION_DELTA_TIME, IterationStep, ParamValue, RenderOptions,
    compute_iteration_groups, is_particle_state_name, iteration_schedule, wrap01,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn effect(id: &str) -> IterationStep {
    IterationStep::Effect {
        effect_id: id.into(),
        params: BTreeMap::new(),
    }
}

fn effect_with(id: &str, params: &[(&str, i32)]) -> IterationStep {
    IterationStep::Effect {
        effect_id: id.into(),
        params: params
            .iter()
            .map(|(name, value)| (name.to_string(), ParamValue::Int(*value)))
            .collect(),
    }
}

#[test]
fn particle_name_contract_and_pure_grouping_are_exact() {
    for name in [
        "global_xyz",
        "global_vel",
        "global_rgba",
        "global_life_data",
        "global_points_trail",
        "global_dla_base_color",
        "global_flock_base_color",
    ] {
        assert!(is_particle_state_name(name), "{name}");
    }
    for name in [
        "global_rd_state",
        "global_flow3d_state1",
        "global_accum",
        "global_base_color",
        "global__base_color",
        "global_dla_BaseColor",
        "global_dla_base_color2",
    ] {
        assert!(!is_particle_state_name(name), "{name}");
    }
    let groups = compute_iteration_groups(&[
        effect("render/pointsEmit"),
        effect("points/flow"),
        effect("filter/invert"),
        effect("synth/reactionDiffusion"),
    ])
    .unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|group| (group.iterated, group.is_loop, group.steps.len()))
            .collect::<Vec<_>>(),
        [(true, false, 2), (false, false, 1), (true, false, 1)]
    );
}

#[test]
fn read_write_and_second_particle_owner_split_groups() {
    let groups = compute_iteration_groups(&[
        effect("render/pointsEmit"),
        effect("points/flow"),
        IterationStep::Write,
        IterationStep::Read,
        effect("render/pointsEmit"),
        effect("points/life"),
    ])
    .unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|group| (group.iterated, group.steps.len()))
            .collect::<Vec<_>>(),
        [(true, 2), (false, 1), (false, 1), (true, 2)]
    );
}

#[test]
fn flow3d_reevaluates_animated_noise3d_per_tick_while_preserving_static_and_zero_iteration_chains()
{
    let flow = effect_with("filter3d/flow3d", &[("iterationCount", 2)]);
    let animated = effect_with("synth3d/noise3d", &[("speed", 1)]);
    let static_noise = effect_with("synth3d/noise3d", &[("speed", 0)]);
    let zero_flow = effect_with("filter3d/flow3d", &[("iterationCount", 0)]);
    let groups = |steps: &[IterationStep]| {
        compute_iteration_groups(steps)
            .unwrap()
            .into_iter()
            .map(|group| (group.iterated, group.steps.len()))
            .collect::<Vec<_>>()
    };
    assert_eq!(groups(&[animated.clone(), flow.clone()]), [(true, 2)]);
    assert_eq!(
        groups(&[static_noise.clone(), flow.clone()]),
        [(false, 1), (true, 1)]
    );
    assert_eq!(
        groups(&[animated.clone(), zero_flow]),
        [(false, 1), (true, 1)]
    );
    // The join survives boundary-free neighbors exactly like the CPU planner:
    // a second flow3d after a merged pair stays its own group.
    assert_eq!(
        groups(&[animated.clone(), flow.clone(), flow.clone()]),
        [(true, 2), (true, 1)]
    );
}

#[test]
fn points_emit_reruns_animated_image_generator_input_per_iteration_and_leaves_other_shapes_alone() {
    // The authority renders the whole chain every frame, so pointsEmit colors
    // agents from its input at that frame's time; evaluating an animated perlin
    // once would color every agent from the final frame.
    let emit = effect_with("render/pointsEmit", &[("iterationCount", 3)]);
    let zero_emit = effect_with("render/pointsEmit", &[("iterationCount", 0)]);
    let animated = |speed: f32| IterationStep::Effect {
        effect_id: "synth/perlin".into(),
        params: BTreeMap::from([("speed".to_string(), ParamValue::Float(speed))]),
    };
    let shape = |steps: &[IterationStep]| {
        compute_iteration_groups(steps)
            .unwrap()
            .into_iter()
            .map(|group| (group.iterated, group.steps.len()))
            .collect::<Vec<_>>()
    };
    let merged = compute_iteration_groups(&[animated(1.0), emit.clone()]).unwrap();
    assert_eq!(
        merged
            .iter()
            .map(|group| (group.iterated, group.steps.len()))
            .collect::<Vec<_>>(),
        [(true, 2)]
    );
    assert!(
        matches!(&merged[0].steps[0], IterationStep::Effect { effect_id, .. } if effect_id == "synth/perlin"),
        "the animated input generator re-runs inside the group"
    );
    assert_eq!(
        shape(&[animated(0.0), emit.clone()]),
        [(false, 1), (true, 1)]
    );
    assert_eq!(
        shape(&[effect("synth/perlin"), emit.clone()]),
        [(false, 1), (true, 1)]
    );
    assert_eq!(shape(&[animated(1.0), zero_emit]), [(false, 1), (true, 1)]);
    // A volume generator keeps its shape, and an iterated image generator
    // already re-runs as its own group.
    assert_eq!(
        shape(&[effect_with("synth3d/noise3d", &[("speed", 1)]), emit]),
        [(false, 1), (true, 1)]
    );
    assert_eq!(
        shape(&[
            effect_with("synth/cellularAutomata", &[("speed", 10)]),
            effect_with("render/pointsEmit", &[("iterationCount", 3)]),
        ]),
        [(true, 1), (true, 1)]
    );
}

#[test]
fn animated_image_feeds_feedback_and_loops_only_when_a_step_is_due() {
    let animated = effect_with("synth/noise", &[("speed", 1)]);
    for count in [0, 2] {
        let feedback = effect_with("filter/feedback", &[("iterationCount", count)]);
        let begin = effect_with("render/loopBegin", &[("iterationCount", count)]);
        let expected = if count == 0 { 2 } else { 1 };
        let groups = compute_iteration_groups(&[animated.clone(), feedback]).unwrap();
        assert_eq!(groups.len(), expected);
        let groups = compute_iteration_groups(&[
            animated.clone(),
            begin,
            effect("filter/invert"),
            effect("render/loopEnd"),
        ])
        .unwrap();
        assert_eq!(groups.len(), expected);
        assert!(groups.last().unwrap().is_loop);
    }
}

#[test]
fn balanced_loop_is_one_group_and_planner_defends_invalid_regions() {
    let balanced = compute_iteration_groups(&[
        effect("render/loopBegin"),
        effect("filter/invert"),
        effect("render/loopEnd"),
    ])
    .unwrap();
    assert_eq!(
        (balanced.len(), balanced[0].is_loop, balanced[0].steps.len()),
        (1, true, 3)
    );

    for (steps, message) in [
        (
            vec![effect("render/loopEnd")],
            "loopEnd has no matching loopBegin",
        ),
        (
            vec![effect("render/loopBegin"), effect("filter/invert")],
            "loopBegin has no matching loopEnd",
        ),
        (
            vec![effect("render/loopBegin"), effect("render/loopBegin")],
            "Nested loop iteration groups are not supported",
        ),
        (
            vec![effect("render/loopBegin"), IterationStep::Write],
            "Loop iteration group cannot cross a read/write boundary",
        ),
    ] {
        assert!(
            compute_iteration_groups(&steps)
                .unwrap_err()
                .to_string()
                .contains(message)
        );
    }
}

#[test]
fn scheduled_ticks_stay_on_their_grid_after_f32_rounding() {
    for step in -600_i32..=600 {
        let time = (f64::from(step) / 600.0) as f32;
        let expected = (f64::from(step.rem_euclid(600)) / 600.0) as f32;
        assert_eq!(iteration_schedule(1, time)[0].time, expected, "{step}");
    }
    let before = f32::from_bits(0.7_f32.to_bits() - 1);
    assert_eq!(iteration_schedule(1, before)[0].time, 419.0 / 600.0);
}

#[test]
fn schedule_uses_exact_fixed_delta_frame_and_positive_wrap() {
    let schedule = iteration_schedule(4, 0.5);
    assert_eq!(schedule.len(), 4);
    assert_eq!(ITERATION_DELTA_TIME, 1.0_f32 / 600.0_f32);
    assert_eq!(schedule[3].frame, 3);
    assert_eq!(schedule[3].time, 0.5);
    assert_eq!(schedule[3].delta_time, ITERATION_DELTA_TIME);
    assert!((schedule[0].time - 0.495).abs() < 1e-6);
    let near_zero = iteration_schedule(4, 0.001);
    assert_eq!(near_zero[0].time, 597.0 / 600.0);
    assert_eq!(near_zero[3].time, 0.0);
    assert_eq!(iteration_schedule(4, 1.001), near_zero);
    assert_eq!(iteration_schedule(1, -0.001)[0].time, 599.0 / 600.0);
    assert_eq!(wrap01(-0.25), 0.75);
    assert!(iteration_schedule(0, 0.5).is_empty());
}

#[test]
fn schedule_is_periodic_across_loops_and_keeps_one_delta_per_step() {
    // Each due step is reconstructed from the loop grid independently, so a
    // schedule longer than one loop repeats its grid phase exactly.
    let long = iteration_schedule(1_201, 0.5);
    assert_eq!(long.len(), 1_201);
    for (frame, entry) in long.iter().enumerate() {
        assert_eq!(entry.frame as usize, frame);
        assert_eq!(entry.delta_time, ITERATION_DELTA_TIME, "{frame}");
        assert!(
            entry.time >= 0.0 && entry.time < 1.0,
            "{frame} {}",
            entry.time
        );
    }
    for frame in 0..=600_usize {
        assert_eq!(long[frame].time, long[frame + 600].time, "{frame}");
    }

    // An exact grid tick wraps to zero and lands one tick behind it in front.
    let wrapped = iteration_schedule(2, 1.0);
    assert_eq!(wrapped[0].time, 599.0 / 600.0);
    assert_eq!(wrapped[1].time, 0.0);
    assert_eq!(iteration_schedule(2, 0.0), wrapped);

    // wrap01 is a positive fractional residue: exact on the grid ticks, zero
    // at one, and never negative or non-finite for finite inputs. Negative
    // inputs lose a few f32 ulps to cancellation in `1.0 + value`.
    for step in 0..=600_i32 {
        let value = step as f32 / 600.0;
        assert_eq!(
            wrap01(value),
            f64::from(step.rem_euclid(600)) as f32 / 600.0
        );
    }
    for step in -1_200_i32..0 {
        let value = step as f32 / 600.0;
        let wrapped = wrap01(value);
        let expected = f64::from(step.rem_euclid(600)) as f32 / 600.0;
        assert!((0.0..1.0).contains(&wrapped), "{step} {wrapped}");
        assert!((wrapped - expected).abs() <= 1e-6, "{step} {wrapped}");
    }
    assert_eq!(wrap01(1.0), 0.0);
    assert_eq!(wrap01(600.5), 0.5);
    assert!(wrap01(f32::INFINITY).is_nan());

    // A residue a few ulps below a whole loop rounds up to exactly one, and
    // `-0.0` keeps its sign, so the racy ends fold back into `[0, 1)` with a
    // positive zero rather than leaving a time of 1.0 or -0.0.
    for step in [-1e-9_f32, -1e-8, -1e-20, -f32::MIN_POSITIVE] {
        let wrapped = wrap01(step);
        assert_eq!(wrapped, 0.0, "{step:e}");
        assert_eq!(wrapped.to_bits(), 0, "{step:e}");
    }
    assert_eq!(wrap01(-0.0_f32).to_bits(), 0);
    assert_eq!(wrap01(-0.0_f32), wrap01(0.0));
    // Only an infinitely negative time can round `0 - value` onto one.
    assert_eq!(wrap01(-f32::MAX).to_bits(), 0);
}

#[test]
fn cellular_automata_resets_and_matches_js_n1_n4_oracles() {
    let source = |count| {
        format!("search synth; cellularAutomata(zoom:1,seed:1,iterationCount:{count}).write(o0)")
    };
    let options = RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().unwrap();
    let n1 = renderer.render(&source(1), &options).unwrap().surface;
    let n4 = renderer.render(&source(4), &options).unwrap().surface;
    let n4_again = renderer.render(&source(4), &options).unwrap().surface;
    assert_ne!(n1, n4);
    assert_eq!(n4, n4_again);
    assert_eq!(
        format!("{:x}", Sha256::digest(n1.to_rgba8())),
        "880a61dab9be88cc3429b0cab3a0f8afe4c82886b921a4cbca5c39a466843810"
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(n4.to_rgba8())),
        "2e3905c0cce91bc2eab96059a46428e68232cab214fb7b1b88a064a2b0ff9ce8"
    );
}

#[test]
fn navier_stokes_matches_js_n1_n4_full_frame_oracles() {
    let source = |count| format!("search synth; navierStokes(iterationCount:{count}).write(o0)");
    let options = RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().unwrap();
    let n1 = renderer.render(&source(1), &options).unwrap().surface;
    let n4 = renderer.render(&source(4), &options).unwrap().surface;
    // A pressure pass owns the repeats. Both requests render one outer step
    // using the shared integer hash from the pinned CPU oracle.
    assert_eq!(
        format!("{:x}", Sha256::digest(n1.to_rgba8())),
        "463335940e5f687e9d2371e35d7ef6e61f9ed378771478235a6278f209f28229"
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(n4.to_rgba8())),
        "463335940e5f687e9d2371e35d7ef6e61f9ed378771478235a6278f209f28229"
    );
}

#[test]
fn zero_iteration_image_effect_returns_byte_exact_input() {
    let options = RenderOptions {
        width: 4,
        height: 4,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().unwrap();
    let direct = renderer
        .render("search synth; solid(color:#369).write(o0)", &options)
        .unwrap()
        .surface;
    let bypassed = renderer
        .render(
            "search synth,filter; solid(color:#369).feedback(iterationCount:0).write(o0)",
            &options,
        )
        .unwrap()
        .surface;
    assert_eq!(direct, bypassed);
}
