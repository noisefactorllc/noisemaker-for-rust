//! State expressions are evaluated against the current render or loop step.
//! The authoring seed belongs to the call that receives the expression.
use crate::automation::math_round;
use crate::catalog::{EffectDefinition, ParameterSpec};
use crate::iteration::{IterationFrame, STEPS_PER_LOOP};
use crate::{RenderError, RenderOptions, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum ScalarExpression {
    Bool(bool),
    Number(f64),
    State(String),
    Unary(String, Box<Self>),
    Binary(String, Box<Self>, Box<Self>),
    Math(String, Vec<Self>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct StateParameter {
    pub(crate) expression: ScalarExpression,
    pub(crate) call_seed: u32,
}

pub(super) fn state_name(name: &str) -> bool {
    matches!(name, "time" | "frame" | "seed" | "deltaTime")
}

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub(crate) time: f64,
    frame: u32,
    delta_time: f64,
    width: u32,
    height: u32,
    pub(crate) legacy: bool,
    pub(crate) from_dsl: bool,
}

impl Frame {
    pub(crate) fn new(options: &RenderOptions, legacy: bool) -> Self {
        Self {
            time: f64::from(options.time),
            frame: options.frame,
            delta_time: f64::from(options.delta_time),
            width: options.width,
            height: options.height,
            legacy,
            from_dsl: true,
        }
    }

    pub(crate) fn direct(options: &RenderOptions) -> Self {
        Self {
            from_dsl: false,
            ..Self::new(options, false)
        }
    }

    pub(crate) fn at(self, step: IterationFrame) -> Self {
        // Functions use binary64 grid time before the shader upload rounds it.
        // Recover the tick so half-integer results still round toward +infinity.
        let time = f64::from(step.time);
        Self {
            time: if self.legacy {
                time
            } else {
                (time * STEPS_PER_LOOP).round() / STEPS_PER_LOOP
            },
            frame: step.frame,
            delta_time: 1.0 / STEPS_PER_LOOP,
            ..self
        }
    }
}

fn invalid(message: impl Into<String>) -> RenderError {
    RenderError::InvalidParameter {
        message: message.into(),
    }
}

impl ScalarExpression {
    fn is_boolean(&self) -> bool {
        matches!(self, Self::Bool(_))
            || matches!(self, Self::Binary(op, _, _) if op == ">" || op == "<")
    }

    fn eval(&self, state: Frame, seed: u32) -> Result<f64, RenderError> {
        let apply = |x: &Self| x.eval(state, seed);
        Ok(match self {
            Self::Bool(value) => f64::from(u8::from(*value)),
            Self::Number(n) => *n,
            Self::State(name) => match name.as_str() {
                "time" => state.time,
                "frame" => f64::from(state.frame),
                "deltaTime" => state.delta_time,
                "seed" => f64::from(seed),
                "resolution[0]" => f64::from(state.width),
                "resolution[1]" => f64::from(state.height),
                _ => return Err(invalid(format!("Unknown function state value '{name}'"))),
            },
            Self::Unary(op, a) => match op.as_str() {
                "-" => -apply(a)?,
                "+" => apply(a)?,
                _ => return Err(invalid("Unsupported scalar function expression")),
            },
            Self::Binary(op, a, b) => {
                let (a, b) = (apply(a)?, apply(b)?);
                match op.as_str() {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "/" => a / b,
                    "%" => a % b,
                    ">" => f64::from(u8::from(a > b)),
                    "<" => f64::from(u8::from(a < b)),
                    _ => return Err(invalid("Unsupported scalar function expression")),
                }
            }
            Self::Math(func, args) => {
                let values = args.iter().map(apply).collect::<Result<Vec<_>, _>>()?;
                let first = values.first().copied().unwrap_or(f64::NAN);
                match func.as_str() {
                    "abs" => first.abs(),
                    "ceil" => first.ceil(),
                    "cos" => first.cos(),
                    "floor" => first.floor(),
                    "log" => first.ln(),
                    "round" => math_round(first),
                    "sin" => first.sin(),
                    "sqrt" => first.sqrt(),
                    "min" | "max" if values.iter().any(|v| v.is_nan()) => f64::NAN,
                    "min" => values.into_iter().fold(f64::INFINITY, f64::min),
                    "max" => values.into_iter().fold(f64::NEG_INFINITY, f64::max),
                    _ => return Err(invalid(format!("Unknown math function '{func}'"))),
                }
            }
        })
    }
}

impl StateParameter {
    pub(crate) fn resolve(
        &self,
        state: Frame,
        effect: &EffectDefinition,
        name: &str,
        spec: &ParameterSpec,
    ) -> Result<Value, RenderError> {
        let integer = spec.parameter_type == "int";
        if integer && !state.legacy {
            // Texture dimensions remain tied to the allocation, including
            // on a joining step that inherits another owner's textures.
            for texture in effect.textures.values() {
                for dimension in ["width", "height"] {
                    let Some(rule) = texture.get(dimension) else {
                        continue;
                    };
                    if ["param", "screenDivide"]
                        .iter()
                        .any(|key| rule.get(*key).and_then(|v| v.as_str()) == Some(name))
                    {
                        let default = rule
                            .get("paramDefault")
                            .filter(|v| !v.is_null())
                            .or_else(|| rule.get("default"))
                            .filter(|v| !v.is_null())
                            .unwrap_or(&spec.default);
                        if let Some(value) = default.as_f64() {
                            return Ok(Value::Int(value as i32));
                        }
                    }
                }
            }
        }
        let raw = self.expression.eval(state, self.call_seed)?;
        match spec.parameter_type.as_str() {
            "bool" | "boolean" => Ok(Value::Bool(raw != 0.0 && !raw.is_nan())),
            "int" if !state.legacy => {
                if !raw.is_finite() || self.expression.is_boolean() {
                    return Err(invalid(format!(
                        "Expected a finite number for integer state '{name}'"
                    )));
                }
                let bound = |field: &str| {
                    crate::param::valid_discrete_int_bound(
                        spec.metadata.get(field).and_then(|v| v.as_f64()),
                    )
                };
                // Only the clamped result reaches the uniform, so the value is
                // checked after the bounds apply.
                crate::param::coerce_discrete_int(name, raw, bound("min"), bound("max"), true, true)
                    .map(Value::Int)
                    .map_err(|_| {
                        invalid(format!(
                            "Integer state for '{name}' must have magnitude below 2^24"
                        ))
                    })
            }
            // The CPU evaluator passes these numbers through, including
            // non-finite results at frame zero and legacy integer inputs.
            "float" | "int" | "member" | "enum" | "palette" => Ok(Value::Float(raw)),
            _ => Err(invalid(format!("Invalid state parameter '{name}'"))),
        }
    }
}
