// Apple M4 Metal float32 lowering for the CPU-authority kernels, mirroring
// the JavaScript oracle's glsl-runtime.js lowering: the multi-term
// float32 FMA quarter-turn reduction `x * (2 / pi) - q`, the hardware
// `sin_pt_2` product `y * P(y)` with UQ0.23 input truncation and accumulator
// bias, the exactly rounded float32 fused multiply-add, and the FMA-scheduled
// column-major mat2 * vec2 rotate multiply. Operands are f64 Numbers holding
// float32 values, like the oracle's JavaScript runtime.

const TWO_OVER_PI: f64 = 2.0 / std::f64::consts::PI;
const HALF_PI: f64 = std::f64::consts::FRAC_PI_2;
const TWO_OVER_PI_HI: f64 = TWO_OVER_PI as f32 as f64;
const TWO_OVER_PI_LO: f64 = (TWO_OVER_PI - TWO_OVER_PI_HI) as f32 as f64;
const TWO_OVER_PI_LO2: f64 = ((TWO_OVER_PI - TWO_OVER_PI_HI) - TWO_OVER_PI_LO) as f32 as f64;
const UQ0_23_SCALE: f64 = 8388608.0;
// 2 ** -26, exact in f64.
const SIN_PT2_BIAS: f64 = 1.0 / 67108864.0;

// Math.fround: round to float32, keep the value as an f64 Number.
fn f32_held(value: f64) -> f64 {
    f64::from(value as f32)
}

// JavaScript Math.round: floor(x + 0.5) with ties toward +Infinity and -0
// preserved for negative inputs that round to zero.
fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let rounded = (value + 0.5).floor();
    if rounded == 0.0 && value < 0.0 {
        -0.0
    } else {
        rounded
    }
}

// Exactly rounded float32 fused multiply-add of float32 operands, using the
// oracle's double-arithmetic error-free transformation over f64 Numbers.
pub(crate) fn fma32(a: f64, b: f64, c: f64) -> f64 {
    let product = a * b;
    let sum = product + c;
    let back = sum - product;
    let error = (product - (sum - back)) + (c - back);
    let rounded = f32_held(sum);
    if error == 0.0 || rounded == sum {
        return rounded;
    }
    let toward_sum_positive = sum > rounded;
    let neighbor = if rounded == 0.0 {
        let smallest = f64::from(f32::from_bits(1));
        if toward_sum_positive {
            smallest
        } else {
            -smallest
        }
    } else {
        let rounded_bits = (rounded as f32).to_bits();
        let increment: u32 = if (rounded > 0.0) == toward_sum_positive {
            1
        } else {
            u32::MAX
        };
        f64::from(f32::from_bits(rounded_bits.wrapping_add(increment)))
    };
    if (rounded + neighbor) / 2.0 != sum {
        return rounded;
    }
    if error > 0.0 {
        rounded.max(neighbor)
    } else {
        rounded.min(neighbor)
    }
}

fn sin_pt_2_product(y: f64) -> f64 {
    if y == 0.0 {
        return 0.0;
    }
    let yq = (y * UQ0_23_SCALE).floor() / UQ0_23_SCALE;
    let quotient = if yq == 0.0 {
        HALF_PI
    } else {
        (yq * HALF_PI).sin() / yq
    };
    f32_held(y * f32_held(quotient - SIN_PT2_BIAS))
}

fn reduce_quarter_turn(value: f64) -> (f64, f64) {
    let x = f32_held(value);
    let q = js_round(x * TWO_OVER_PI);
    let t = if q.abs() <= UQ0_23_SCALE {
        fma32(
            x,
            TWO_OVER_PI_LO2,
            fma32(x, TWO_OVER_PI_LO, fma32(x, TWO_OVER_PI_HI, -q)),
        )
    } else {
        f32_held(x * TWO_OVER_PI - q)
    };
    (q, t)
}

// t < 0 || Object.is(t, -0): the finite sign bit, without promoting -0's
// comparison to 0 < t like a plain `<` would.
fn t_negative(t: f64) -> bool {
    t.is_sign_negative()
}

pub(crate) fn metal_sin(value: f64) -> f64 {
    if !value.is_finite() {
        return f64::NAN;
    }
    if value == 0.0 {
        return value;
    }
    let (q, t) = reduce_quarter_turn(value);
    let quad = ((q % 4.0) + 4.0) % 4.0;
    let ys = t.abs();
    let (mag, neg) = if quad as i64 & 1 != 0 {
        (sin_pt_2_product(f32_held(1.0 - ys)), quad == 3.0)
    } else {
        (
            sin_pt_2_product(ys),
            (quad == 2.0) != (t < 0.0 || t_negative(t)),
        )
    };
    if neg { -mag } else { mag }
}

pub(crate) fn metal_cos(value: f64) -> f64 {
    if !value.is_finite() {
        return f64::NAN;
    }
    if value == 0.0 {
        return 1.0;
    }
    let (q, t) = reduce_quarter_turn(value);
    let quad = ((q % 4.0) + 4.0) % 4.0;
    let ys = t.abs();
    let (mag, neg) = if quad as i64 & 1 != 0 {
        (
            sin_pt_2_product(ys),
            (quad == 1.0) != (t < 0.0 || t_negative(t)),
        )
    } else {
        (sin_pt_2_product(f32_held(1.0 - ys)), quad == 2.0)
    };
    if neg { -mag } else { mag }
}

// Column-major 2x2 rotation matrix multiply matching Metal's FMA schedule:
// `fma(c, vx, f32(s * vy))` and `fma(c, vy, f32((-s) * vx))`. `matrix` holds
// the flat column-major lanes [c, -s, s, c]; `uv` is overwritten in place.
pub(crate) fn metal_rotate_mat2_vec2(matrix: &[f32], uv: &mut [f32]) {
    let vx = f32_held(f64::from(uv[0]));
    let vy = f32_held(f64::from(uv[1]));
    uv[0] = fma32(
        f32_held(f64::from(matrix[0])),
        vx,
        f32_held(f64::from(matrix[2]) * vy),
    ) as f32;
    uv[1] = fma32(
        f32_held(f64::from(matrix[3])),
        vy,
        f32_held(f64::from(matrix[1]) * vx),
    ) as f32;
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference values captured from the oracle's glsl-runtime.js lowering
    // (fma32, sin_pt_2, quarter-turn reduction) over the f64 angles below.
    #[test]
    fn quarter_turn_trig_matches_the_oracle_reference() {
        for &(angle, sin, cos) in &[
            (0.0_f64, 0.0_f64, 1.0_f64),
            (std::f64::consts::FRAC_PI_2, 1.0, -4.371_138_828_673_793e-8),
            (std::f64::consts::PI, -8.742_277_657_347_586e-8, -1.0),
            (
                3.0 * std::f64::consts::FRAC_PI_2,
                -1.0,
                1.192_488_152_668_147_4e-8,
            ),
            (
                std::f64::consts::FRAC_PI_4,
                0.707_106_769_084_930_4,
                0.707_106_769_084_930_4,
            ),
            (
                -std::f64::consts::FRAC_PI_4,
                -0.707_106_769_084_930_4,
                0.707_106_769_084_930_4,
            ),
            (2.5, 0.598_472_177_982_330_3, -0.801_143_527_030_944_8),
            (-2.5, -0.598_472_177_982_330_3, -0.801_143_527_030_944_8),
            (
                179.0 * std::f64::consts::PI / 180.0,
                0.017_452_459_782_361_984,
                -0.999_847_650_527_954_1,
            ),
            (7.3, 0.850_436_687_469_482_4, 0.526_077_389_717_102),
            (-0.3, -0.295_520_216_226_577_76, 0.955_336_451_530_456_5),
            (1_000_000.0, -0.349_993_497_133_255, 0.936_752_140_522_003_2),
            (123.456, -0.803_938_090_801_239, -0.594_712_913_036_346_4),
        ] {
            assert_eq!(metal_sin(angle), sin, "sin at {angle}");
            assert_eq!(metal_cos(angle), cos, "cos at {angle}");
        }
        assert!(metal_sin(f64::INFINITY).is_nan());
        assert!(metal_cos(f64::NEG_INFINITY).is_nan());
        assert_eq!(metal_sin(-0.0_f64), -0.0_f64);
        assert_eq!(metal_cos(-0.0_f64), 1.0);
    }

    #[test]
    fn fma32_matches_exactly_rounded_f32_fma() {
        // 0.1f32 * 3 rounds to 0.3f32 nearest neighbor cases.
        let a = f64::from(0.1_f32);
        let c = f64::from(0.2_f32);
        let product = f64::from((a * 3.0) as f32);
        assert_eq!(fma32(a, 3.0, c), f32_held(a * 3.0 + c));
        assert_eq!(product, f32_held(a * 3.0));
    }
}
