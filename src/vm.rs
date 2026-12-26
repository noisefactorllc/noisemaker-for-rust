use std::collections::{BTreeMap, BTreeSet};

use crate::catalog::{
    Expression, Function, ParameterQualifier, ProgramIr, Statement, StorageClass,
    VariableDefinition, validate_program_ir,
};
use crate::value::type_error;
use crate::{Runtime, Value, VmError};

pub const STATEMENT_LIMIT: u64 = 1_048_576;
const CALL_DEPTH_LIMIT: usize = 64;

#[derive(Clone, Debug, Default)]
pub struct PixelContext {
    pub uniforms: BTreeMap<String, Value>,
    pub globals: BTreeMap<String, Value>,
    pub builtins: BTreeMap<String, Value>,
    pub varyings: BTreeMap<String, Value>,
}

pub type ShaderOutputs = BTreeMap<String, Value>;

fn expression_value_type(expression: &Expression) -> &crate::catalog::Type {
    match expression {
        Expression::Literal { value_type, .. }
        | Expression::Identifier { value_type, .. }
        | Expression::Member { value_type, .. }
        | Expression::Index { value_type, .. }
        | Expression::Unary { value_type, .. }
        | Expression::Postfix { value_type, .. }
        | Expression::Conditional { value_type, .. }
        | Expression::Binary { value_type, .. }
        | Expression::Assignment { value_type, .. }
        | Expression::Construct { value_type, .. }
        | Expression::Call { value_type, .. } => value_type,
    }
}

#[derive(Clone, Debug)]
struct Binding {
    value: Value,
    writable: bool,
    hoisted: bool,
}

#[derive(Clone, Debug)]
enum PathPart {
    Member(String),
    Index(usize),
    Swizzle(String),
}

#[derive(Clone, Debug)]
struct LValue {
    frame: usize,
    name: String,
    path: Vec<PathPart>,
}

#[derive(Clone, Debug)]
enum Flow {
    Next,
    Return(Value),
    Break,
    Continue,
    Discard,
}

/// Interpreter for the checked, typed structural shader IR.
#[derive(Clone, Debug)]
pub struct ShaderVm {
    program: ProgramIr,
    runtime: Runtime,
    structs: BTreeMap<String, Vec<(String, String)>>,
    function_indices: BTreeMap<String, usize>,
    temporal_aberration_factory_compatibility: bool,
    javascript_simplex_corner_compatibility: bool,
    javascript_lcg_hash_compatibility: bool,
    float_bit_pin: bool,
    javascript_pattern_smoothstep_compatibility: bool,
    javascript_sine_hash_random_functions: BTreeSet<String>,
    cpu_number_semantics: bool,
    integer_division: bool,
    scopes: Vec<BTreeMap<String, Binding>>,
    root_frame: usize,
    statement_count: u64,
    call_depth: usize,
    // Canonical kernels declare their output arrays once per kernel bind and
    // never reset them per pixel; branches that skip an output leave the
    // previous pixel's value in place. Mirror that closure-variable lifetime.
    persisted_outputs: BTreeMap<String, Value>,
}

impl ShaderVm {
    pub fn new(program: &ProgramIr, runtime: Runtime) -> Result<Self, VmError> {
        validate_program_ir(program).map_err(|error| VmError::InvalidIr {
            message: error.to_string(),
        })?;
        let structs = program
            .structs
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
                    s.fields
                        .iter()
                        .map(|f| (f.name.clone(), f.value_type.0.clone()))
                        .collect(),
                )
            })
            .collect();
        let function_indices = program
            .functions
            .iter()
            .enumerate()
            .map(|(index, function)| (function.mangled_name.clone(), index))
            .collect();
        let javascript_sine_hash_random_functions = program
            .functions
            .iter()
            .filter(|function| is_javascript_sine_hash_random(function))
            .map(|function| function.mangled_name.clone())
            .collect();
        let javascript_ticker_program = program
            .functions
            .iter()
            .any(|function| function.name == "ticker_row_mask");
        let cpu_number_semantics = program.cpu_murmur_functions.is_some();
        let javascript_lcg_hash_compatibility =
            program.functions.iter().any(is_javascript_lcg_hash_uint);
        let mut runtime = runtime;
        if javascript_ticker_program {
            runtime.set_javascript_arithmetic_uint_shift(true);
        }
        Ok(Self {
            program: program.clone(),
            runtime,
            structs,
            function_indices,
            temporal_aberration_factory_compatibility: false,
            javascript_simplex_corner_compatibility: false,
            javascript_lcg_hash_compatibility,
            float_bit_pin: program.functions.iter().any(is_float_bit_pin),
            javascript_pattern_smoothstep_compatibility: false,
            javascript_sine_hash_random_functions,
            cpu_number_semantics,
            integer_division: false,
            scopes: Vec::new(),
            root_frame: 0,
            statement_count: 0,
            call_depth: 0,
            persisted_outputs: BTreeMap::new(),
        })
    }

    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }
    pub fn runtime_mut(&mut self) -> &mut Runtime {
        &mut self.runtime
    }

    pub(crate) fn set_temporal_aberration_factory_compatibility(&mut self, enabled: bool) {
        self.temporal_aberration_factory_compatibility = enabled;
    }

    pub(crate) fn set_javascript_simplex_corner_compatibility(&mut self, enabled: bool) {
        self.javascript_simplex_corner_compatibility = enabled;
    }

    pub(crate) fn set_javascript_pattern_smoothstep_compatibility(&mut self, enabled: bool) {
        self.javascript_pattern_smoothstep_compatibility = enabled;
    }

    pub fn run_pixel(
        &mut self,
        context: &PixelContext,
        outputs: &mut ShaderOutputs,
    ) -> Result<(), VmError> {
        self.statement_count = 0;
        self.call_depth = 0;
        self.scopes.clear();
        self.scopes.push(BTreeMap::new());
        self.root_frame = 0;
        for uniform in self.program.uniforms.clone() {
            let value = context.uniforms.get(&uniform.name).cloned().unwrap_or(
                self.runtime
                    .default_value(&uniform.value_type.0, &self.structs)?,
            );
            self.define(&uniform.name, value, false)?;
        }
        for (name, value) in &context.varyings {
            self.define(name, value.clone(), false)?;
        }
        for varying in self.program.varyings.clone().into_iter().chain([
            "v_texCoord".into(),
            "vTexCoord".into(),
            "texCoord".into(),
        ]) {
            if self.resolve(&varying).is_none() {
                self.define(&varying, Value::Vec(vec![0.0, 0.0]), false)?;
            }
        }
        for (name, value) in &context.builtins {
            self.define(name, value.clone(), false)?;
        }
        for (name, value) in [
            ("gl_FragCoord", Value::Vec(vec![0.0; 4])),
            ("gl_PointCoord", Value::Vec(vec![0.0; 2])),
            ("gl_FragDepth", Value::Float(0.0)),
            ("gl_VertexID", Value::Int(0)),
            ("gl_InstanceID", Value::Int(0)),
            ("gl_PointSize", Value::Float(0.0)),
        ] {
            if self.resolve(name).is_none() {
                self.define(
                    name,
                    value,
                    name == "gl_FragDepth" || name == "gl_PointSize",
                )?;
            }
        }
        for global in self.program.globals.clone() {
            let value = if self.persisted_outputs.contains_key(&global.name) {
                self.persisted_outputs
                    .get(&global.name)
                    .cloned()
                    .unwrap_or(Value::Float(0.0))
            } else if let Some(initializer) = &global.initializer {
                self.eval(initializer)?
            } else {
                self.variable_default(&global)?
            };
            self.define(&global.name, value, true)?;
        }
        for (name, value) in &context.globals {
            self.write_root(name, value.clone())?;
        }
        match self.call_function("main__void", &[])? {
            Flow::Discard => return Err(VmError::Discarded),
            Flow::Next | Flow::Return(_) => {}
            Flow::Break | Flow::Continue => {
                return Err(VmError::InvalidIr {
                    message: "loop flow escaped main".into(),
                });
            }
        }
        outputs.clear();
        for name in self.program.outputs.clone() {
            let value = self.read_root(&name)?.clone();
            self.persisted_outputs.insert(name.clone(), value.clone());
            outputs.insert(name, value);
        }
        Ok(())
    }

    fn tick(&mut self) -> Result<(), VmError> {
        self.statement_count = self.statement_count.saturating_add(1);
        if self.statement_count > STATEMENT_LIMIT {
            Err(VmError::StatementLimit {
                limit: STATEMENT_LIMIT,
            })
        } else {
            Ok(())
        }
    }
    fn push(&mut self) {
        self.scopes.push(BTreeMap::new());
    }
    fn pop(&mut self) {
        self.scopes.pop();
    }
    fn define(&mut self, name: &str, value: Value, writable: bool) -> Result<(), VmError> {
        let scope = self.scopes.last_mut().unwrap();
        if scope
            .insert(
                name.into(),
                Binding {
                    value,
                    writable,
                    hoisted: false,
                },
            )
            .is_some()
        {
            return Err(VmError::InvalidIr {
                message: format!("duplicate runtime binding {name:?}"),
            });
        }
        Ok(())
    }
    fn define_hoisted(&mut self, name: &str, value: Value) -> Result<(), VmError> {
        self.define(name, value, true)?;
        self.scopes
            .last_mut()
            .unwrap()
            .get_mut(name)
            .unwrap()
            .hoisted = true;
        Ok(())
    }
    fn resolve(&self, name: &str) -> Option<usize> {
        (0..self.scopes.len())
            .rev()
            .find(|&i| self.scopes[i].contains_key(name))
    }
    fn read_root(&self, name: &str) -> Result<&Value, VmError> {
        self.scopes[self.root_frame]
            .get(name)
            .map(|b| &b.value)
            .ok_or_else(|| VmError::UnknownVariable { name: name.into() })
    }
    fn write_root(&mut self, name: &str, value: Value) -> Result<(), VmError> {
        let binding = self.scopes[self.root_frame]
            .get_mut(name)
            .ok_or_else(|| VmError::UnknownVariable { name: name.into() })?;
        binding.value = value;
        Ok(())
    }
    fn variable_default(&mut self, variable: &VariableDefinition) -> Result<Value, VmError> {
        if let Some(size) = &variable.array_size {
            let count = self.eval(size)?.as_index()?;
            let base = variable
                .value_type
                .0
                .strip_suffix("[]")
                .ok_or_else(|| type_error("array size on non-array"))?;
            let value = self.runtime.default_value(base, &self.structs)?;
            return Ok(Value::Array(vec![value; count]));
        }
        self.runtime
            .default_value(&variable.value_type.0, &self.structs)
    }

    fn execute_many(&mut self, statements: &[Statement]) -> Result<Flow, VmError> {
        for statement in statements {
            let flow = self.execute(statement)?;
            if !matches!(flow, Flow::Next) {
                return Ok(flow);
            }
        }
        Ok(Flow::Next)
    }
    fn execute(&mut self, statement: &Statement) -> Result<Flow, VmError> {
        self.tick()?;
        match statement {
            Statement::Block { body } => {
                self.push();
                let flow = self.execute_many(body);
                self.pop();
                flow
            }
            Statement::Declaration { declarations } => {
                for declaration in declarations {
                    let value = if let Some(initializer) = &declaration.initializer {
                        let simplex_corner = self
                            .javascript_simplex_corner_compatibility
                            .then(|| javascript_simplex_corner_operands(declaration))
                            .flatten();
                        if let Some((uv, index, dot)) = simplex_corner {
                            let (Value::Vec(uv), Value::Vec(index), Value::Float(dot)) =
                                (self.eval(uv)?, self.eval(index)?, self.eval(dot)?)
                            else {
                                return Err(type_error("simplex corner operand types changed"));
                            };
                            if uv.len() != index.len() || !matches!(uv.len(), 2 | 3) {
                                return Err(type_error("simplex corner vector width changed"));
                            }
                            // The CPU factory evaluates uv - i + dot in Number
                            // precision, then stores the completed vector in f32.
                            Value::Vec(
                                uv.iter()
                                    .zip(index)
                                    .map(|(uv, index)| {
                                        (f64::from(*uv) - f64::from(index) + dot) as f32
                                    })
                                    .collect(),
                            )
                        } else {
                            self.eval(initializer)?
                        }
                    } else {
                        self.variable_default(declaration)?
                    };
                    if let Some(frame) = self.resolve(&declaration.name) {
                        let current_frame = self.scopes.len() - 1;
                        let binding = self.scopes[frame].get_mut(&declaration.name).unwrap();
                        if frame == current_frame || binding.hoisted {
                            binding.value = value;
                            binding.hoisted = false;
                            continue;
                        }
                    }
                    self.define(&declaration.name, value, true)?;
                }
                Ok(Flow::Next)
            }
            Statement::Expression { expression } => {
                self.eval(expression)?;
                Ok(Flow::Next)
            }
            Statement::If {
                hoisted_declarations,
                condition,
                then,
                otherwise,
            } => {
                for declaration in hoisted_declarations {
                    if self.resolve(&declaration.name).is_none() {
                        let value = self.variable_default(declaration)?;
                        self.define_hoisted(&declaration.name, value)?;
                    }
                }
                if self.eval(condition)?.as_condition()? {
                    self.execute(then)
                } else if let Some(otherwise) = otherwise {
                    self.execute(otherwise)
                } else {
                    Ok(Flow::Next)
                }
            }
            Statement::For {
                initializer,
                condition,
                update,
                body,
            } => {
                self.push();
                let result = (|| {
                    if let Some(initializer) = initializer {
                        let flow = self.execute(initializer)?;
                        if !matches!(flow, Flow::Next) {
                            return Ok(flow);
                        }
                    }
                    loop {
                        self.tick()?;
                        if let Some(condition) = condition {
                            if !self.eval(condition)?.as_condition()? {
                                break;
                            }
                        }
                        match self.execute(body)? {
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                            Flow::Discard => return Ok(Flow::Discard),
                            Flow::Next | Flow::Continue => {}
                        }
                        if let Some(update) = update {
                            self.eval(update)?;
                        }
                    }
                    Ok(Flow::Next)
                })();
                self.pop();
                result
            }
            Statement::While { condition, body } => {
                loop {
                    self.tick()?;
                    if !self.eval(condition)?.as_condition()? {
                        break;
                    }
                    match self.execute(body)? {
                        Flow::Break => break,
                        Flow::Continue | Flow::Next => {}
                        flow @ Flow::Return(_) | flow @ Flow::Discard => return Ok(flow),
                    }
                }
                Ok(Flow::Next)
            }
            Statement::DoWhile { condition, body } => {
                loop {
                    self.tick()?;
                    match self.execute(body)? {
                        Flow::Break => break,
                        Flow::Continue | Flow::Next => {}
                        flow @ Flow::Return(_) | flow @ Flow::Discard => return Ok(flow),
                    }
                    if !self.eval(condition)?.as_condition()? {
                        break;
                    }
                }
                Ok(Flow::Next)
            }
            Statement::Return { value } => Ok(Flow::Return(if let Some(value) = value {
                self.eval(value)?
            } else {
                Value::Void
            })),
            Statement::Break => Ok(Flow::Break),
            Statement::Continue => Ok(Flow::Continue),
            Statement::Discard => Ok(Flow::Discard),
        }
    }

    /// Fused per-lane Number evaluation of a vec-typed + - * tree. Returns
    /// None when the tree contains nodes the oracle's transpiler would not
    /// expand into a per-component Number chain (calls, constructs,
    /// ternaries, divides), which then fall back to materialized evaluation.
    fn eval_vec_number_tree(
        &mut self,
        expression: &Expression,
        lane: usize,
    ) -> Result<Option<f64>, VmError> {
        match expression {
            Expression::Binary {
                value_type,
                operator,
                left,
                right,
                ..
            } if matches!(value_type.0.as_str(), "vec2" | "vec3" | "vec4")
                && matches!(operator.as_str(), "+" | "-" | "*") =>
            {
                self.tick()?;
                let l = self.eval_vec_number_tree(left, lane)?;
                let r = self.eval_vec_number_tree(right, lane)?;
                Ok(match (l, r) {
                    (Some(l), Some(r)) => Some(match operator.as_str() {
                        "+" => l + r,
                        "-" => l - r,
                        _ => l * r,
                    }),
                    _ => None,
                })
            }
            Expression::Identifier { .. }
            | Expression::Index { .. }
            | Expression::Member { .. }
            | Expression::Literal { .. } => {
                let value = self.eval(expression)?;
                Ok(number_lane(&value, lane))
            }
            _ => Ok(None),
        }
    }

    fn eval_number_expression(&mut self, expression: &Expression) -> Result<f64, VmError> {
        if let Expression::Binary {
            value_type,
            operator,
            left,
            right,
        } = expression
        {
            if value_type.0 == "float" && matches!(operator.as_str(), "+" | "-" | "*") {
                self.tick()?;
                let left = self.eval_number_expression(left)?;
                let right = self.eval_number_expression(right)?;
                return Ok(match operator.as_str() {
                    "+" => left + right,
                    "-" => left - right,
                    _ => left * right,
                });
            }
        }
        let Value::Float(value) = self.eval(expression)? else {
            return Err(type_error(
                "canonical Number expression requires float operands",
            ));
        };
        Ok(value)
    }

    fn eval_index(&mut self, index: &Expression) -> Result<Value, VmError> {
        let saved = std::mem::replace(&mut self.integer_division, true);
        let result = self.eval(index);
        self.integer_division = saved;
        result
    }

    fn eval(&mut self, expression: &Expression) -> Result<Value, VmError> {
        self.tick()?;
        match expression {
            Expression::Literal {
                value_type, value, ..
            } => literal(value_type.0.as_str(), value),
            Expression::Identifier { name, .. } => {
                let frame = self
                    .resolve(name)
                    .ok_or_else(|| VmError::UnknownVariable { name: name.clone() })?;
                Ok(self.scopes[frame][name].value.clone())
            }
            Expression::Member { object, field, .. } => {
                let value = self.eval(object)?;
                if matches!(value, Value::Struct(_)) {
                    Ok(value.member(field)?.clone())
                } else {
                    value.read_swizzle(field)
                }
            }
            Expression::Index { object, index, .. } => {
                let value = self.eval(object)?;
                let index = self.eval_index(index)?;
                // CPU array lookups with fractional Number indices yield
                // undefined, which the subsequent glyph bitwise operation
                // coerces to zero.
                if self.cpu_number_semantics
                    && matches!(value, Value::Array(_))
                    && (index.as_index().is_err())
                {
                    return Ok(Value::Int(0));
                }
                let index = index.as_index()?;
                read_index(&value, index)
            }
            Expression::Unary {
                operator, operand, ..
            } if operator == "++" || operator == "--" => {
                let lvalue = self.lvalue(operand)?;
                let old = self.read_lvalue(&lvalue)?;
                let one = match old {
                    Value::Uint(_) | Value::UVec(_) => Value::Uint(1),
                    Value::Float(_) | Value::Vec(_) => Value::Float(1.0),
                    _ => Value::Int(1),
                };
                let result =
                    self.runtime
                        .binary(if operator == "++" { "+" } else { "-" }, &old, &one)?;
                self.write_lvalue(&lvalue, result.clone())?;
                Ok(result)
            }
            Expression::Unary {
                operator, operand, ..
            } => {
                let value = self.eval(operand)?;
                self.runtime.unary(operator, &value)
            }
            Expression::Postfix {
                operator, lvalue, ..
            } => {
                let target = self.lvalue(lvalue)?;
                let old = self.read_lvalue(&target)?;
                let one = match old {
                    Value::Uint(_) | Value::UVec(_) => Value::Uint(1),
                    Value::Float(_) | Value::Vec(_) => Value::Float(1.0),
                    _ => Value::Int(1),
                };
                let result =
                    self.runtime
                        .binary(if operator == "++" { "+" } else { "-" }, &old, &one)?;
                self.write_lvalue(&target, result)?;
                Ok(old)
            }
            Expression::Conditional {
                value_type,
                condition,
                when_true,
                when_false,
            } => {
                let selected = if self.eval(condition)?.as_condition()? {
                    self.eval(when_true)
                } else {
                    self.eval(when_false)
                }?;
                self.convert_value(value_type.0.as_str(), &selected)
            }
            Expression::Binary {
                operator,
                left,
                right,
                ..
            } if operator == "&&" => {
                let left = self.eval(left)?;
                if !left.as_bool()? {
                    Ok(Value::Bool(false))
                } else {
                    Ok(Value::Bool(self.eval(right)?.as_bool()?))
                }
            }
            Expression::Binary {
                operator,
                left,
                right,
                ..
            } if operator == "||" => {
                let left = self.eval(left)?;
                if left.as_bool()? {
                    Ok(Value::Bool(true))
                } else {
                    Ok(Value::Bool(self.eval(right)?.as_bool()?))
                }
            }
            Expression::Binary {
                value_type,
                operator,
                left,
                right,
                ..
            } => {
                // In an array address, divide at the integer operation itself:
                // base + last / 2 must select a whole pack even for odd last.
                // Unmarked divisions elsewhere keep the CPU's Number semantics.
                if self.integer_division
                    && operator == "/"
                    && matches!(value_type.0.as_str(), "int" | "uint")
                {
                    let a = self.eval(left)?;
                    let b = self.eval(right)?;
                    return self.runtime.binary(
                        operator,
                        &self.runtime.convert(&value_type.0, &a)?,
                        &self.runtime.convert(&value_type.0, &b)?,
                    );
                }
                if operator == "trunc/"
                    || (self.cpu_number_semantics
                        && operator == "/"
                        && matches!(value_type.0.as_str(), "int" | "uint" | "float"))
                {
                    let a = self.eval(left)?;
                    let b = self.eval(right)?;
                    if let (Some(a), Some(b)) = (number_lane(&a, 0), number_lane(&b, 0)) {
                        let quotient = a / b;
                        return Ok(Value::Float(if operator == "trunc/" {
                            quotient.trunc()
                        } else {
                            quotient
                        }));
                    }
                }
                // The oracle's transpiler lowers vec-typed + - * trees into a
                // per-component Number chain behind one Float32Array store, so
                // the components round once at the store instead of once per
                // materialized intermediate vector.
                let width = match value_type.0.as_str() {
                    "vec2" => Some(2usize),
                    "vec3" => Some(3),
                    "vec4" => Some(4),
                    _ => None,
                };
                if let Some(width) = width {
                    if matches!(operator.as_str(), "+" | "-" | "*") {
                        let mut fused = true;
                        let mut lanes = Vec::with_capacity(width);
                        for lane in 0..width {
                            let l = self.eval_vec_number_tree(left, lane)?;
                            let r = self.eval_vec_number_tree(right, lane)?;
                            match (l, r) {
                                (Some(l), Some(r)) => lanes.push((l, r)),
                                _ => {
                                    fused = false;
                                    break;
                                }
                            }
                        }
                        if fused {
                            self.tick()?;
                            let result = lanes
                                .iter()
                                .map(|(l, r)| match operator.as_str() {
                                    "+" => l + r,
                                    "-" => l - r,
                                    _ => l * r,
                                })
                                .map(|x| x as f32)
                                .collect();
                            return Ok(Value::Vec(result));
                        }
                    }
                }
                let left_value = self.eval(left)?;
                let left_value =
                    self.convert_value(expression_value_type(left).0.as_str(), &left_value)?;
                let right_value = self.eval(right)?;
                let right_value =
                    self.convert_value(expression_value_type(right).0.as_str(), &right_value)?;
                self.runtime.binary(operator, &left_value, &right_value)
            }
            Expression::Assignment {
                operator,
                lvalue,
                value,
                ..
            } => {
                if self.temporal_aberration_factory_compatibility && operator == "=" {
                    if let Expression::Conditional {
                        value_type,
                        condition,
                        when_true,
                        when_false,
                    } = value.as_ref()
                    {
                        let condition = self.eval(condition)?.as_condition()?;
                        let selected = if condition {
                            self.eval(when_true)?
                        } else {
                            self.eval(when_false)?
                        };
                        let selected = self.runtime.convert(&value_type.0, &selected)?;
                        if condition {
                            // The legacy JavaScript factory's generated ternary
                            // evaluates the true branch but omits the surrounding assignment.
                            return Ok(selected);
                        }
                        let target = self.lvalue(lvalue)?;
                        self.write_lvalue(&target, selected.clone())?;
                        return Ok(selected);
                    }
                }
                let target = self.lvalue(lvalue)?;
                let right = self.eval(value)?;
                let result = if operator == "=" {
                    right
                } else {
                    let left = self.read_lvalue(&target)?;
                    if operator == "trunc/="
                        || (operator == "/="
                            && self.cpu_number_semantics
                            && matches!(left, Value::Int(_) | Value::Uint(_) | Value::Float(_)))
                    {
                        match (number_lane(&left, 0), number_lane(&right, 0)) {
                            (Some(a), Some(b)) => Value::Float(if operator == "trunc/=" {
                                (a / b).trunc()
                            } else {
                                a / b
                            }),
                            _ => {
                                return Err(type_error(
                                    "scalar CPU division requires numeric operands",
                                ));
                            }
                        }
                    } else {
                        self.runtime
                            .binary(operator.strip_suffix('=').unwrap(), &left, &right)?
                    }
                };
                self.write_lvalue(&target, result.clone())?;
                Ok(result)
            }
            Expression::Construct {
                value_type,
                arguments,
            } => {
                if let Some(base) = value_type.0.strip_suffix("[]") {
                    if self.structs.contains_key(base) {
                        let values = arguments
                            .iter()
                            .map(|argument| self.eval(argument))
                            .collect::<Result<Vec<_>, _>>()?;
                        if values
                            .iter()
                            .any(|value| !matches!(value, Value::Struct(_)))
                        {
                            return Err(type_error(format!(
                                "{} array constructor requires struct elements",
                                value_type.0
                            )));
                        }
                        return Ok(Value::Array(values));
                    }
                }
                if self.structs.contains_key(&value_type.0) {
                    let fields = self.structs[&value_type.0].clone();
                    let mut result = BTreeMap::new();
                    if arguments.is_empty() {
                        for (name, ty) in fields {
                            result.insert(name, self.runtime.default_value(&ty, &self.structs)?);
                        }
                    } else if arguments.len() == 1 {
                        let value = self.eval(&arguments[0])?;
                        if matches!(value, Value::Struct(_)) {
                            return Ok(value);
                        }
                        if fields.len() == 1 {
                            let (name, ty) = fields.into_iter().next().unwrap();
                            result.insert(name, self.convert_value(&ty, &value)?);
                            return Ok(Value::Struct(result));
                        }
                        return Err(type_error(format!(
                            "{} copy constructor requires a struct value",
                            value_type.0
                        )));
                    } else {
                        if arguments.len() != fields.len() {
                            return Err(type_error(format!(
                                "{} constructor field count mismatch",
                                value_type.0
                            )));
                        }
                        for ((name, ty), arg) in fields.into_iter().zip(arguments) {
                            let value = self.eval(arg)?;
                            result.insert(name, self.convert_value(&ty, &value)?);
                        }
                    }
                    Ok(Value::Struct(result))
                } else {
                    let values = arguments
                        .iter()
                        .map(|arg| self.eval(arg))
                        .collect::<Result<Vec<_>, _>>()?;
                    self.runtime.construct(&value_type.0, &values)
                }
            }
            Expression::Call {
                target, arguments, ..
            } if target.starts_with("builtin:") => {
                if self.javascript_pattern_smoothstep_compatibility
                    && is_javascript_stripe_smoothstep(expression)
                {
                    let edge0 = self.eval_number_expression(&arguments[0])?;
                    let edge1 = self.eval_number_expression(&arguments[1])?;
                    let value = self.eval_number_expression(&arguments[2])?;
                    let t = ((value - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
                    return Ok(Value::Float(f64::from((t * t * (3.0 - 2.0 * t)) as f32)));
                }
                if target == "builtin:fract" {
                    // The transpiler's precision fixes f32-round the
                    // `(m0 + m1) * m2` hash products whose float() casts the IR
                    // elides; reproduce that provenance before fract.
                    if let Some(pairs) = javascript_hash_float32_operands(&arguments[0]) {
                        let lanes = pairs
                            .iter()
                            .map(|(sum, factor)| {
                                let sum = self.eval(sum);
                                let factor = self.eval(factor);
                                // Only the scalar hash tail matches; anything
                                // else falls through to the generic path.
                                let (Ok(sum), Ok(factor)) = (sum, factor) else {
                                    return Err(type_error("not a scalar hash tail"));
                                };
                                match (sum, factor) {
                                    // Scalar hash12: F((m0 + m1) * m2).
                                    (Value::Float(sum), Value::Float(factor)) => {
                                        let product = (sum as f32) * (factor as f32);
                                        Ok(Value::Float(f64::from(product - product.floor())))
                                    }
                                    // Splat hash22: F((m0 + m1) * m2) per lane,
                                    // where the vec + already f32-rounded the sums.
                                    (Value::Vec(sum), Value::Vec(factor))
                                        if sum.len() == factor.len() =>
                                    {
                                        Ok(Value::Vec(
                                            sum.iter()
                                                .zip(factor.iter())
                                                .map(|(a, b)| {
                                                    let product = a * b;
                                                    product - product.floor()
                                                })
                                                .collect(),
                                        ))
                                    }
                                    _ => Err(type_error("not a scalar hash tail")),
                                }
                            })
                            .collect::<Result<Vec<_>, _>>();
                        if let Ok(mut lanes) = lanes {
                            if lanes
                                .iter()
                                .all(|lane| matches!(lane, Value::Float(_) | Value::Vec(_)))
                            {
                                if lanes.len() == 1 {
                                    return Ok(lanes.remove(0));
                                }
                                let mut merged = Vec::new();
                                for lane in lanes {
                                    match lane {
                                        Value::Float(x) => merged.push(x as f32),
                                        Value::Vec(xs) => merged.extend(xs),
                                        _ => unreachable!(),
                                    }
                                }
                                return Ok(Value::Vec(merged));
                            }
                        }
                    }
                }
                let values = arguments
                    .iter()
                    .map(|arg| self.eval(arg))
                    .collect::<Result<Vec<_>, _>>()?;
                if self.cpu_number_semantics
                    && matches!(
                        target.as_str(),
                        "builtin:min" | "builtin:max" | "builtin:clamp"
                    )
                    && values.iter().any(|value| matches!(value, Value::Float(_)))
                    && values.iter().all(|value| {
                        matches!(value, Value::Int(_) | Value::Uint(_) | Value::Float(_))
                    })
                {
                    let numbers = values
                        .iter()
                        .map(|value| Value::Float(number_lane(value, 0).unwrap()))
                        .collect::<Vec<_>>();
                    return self.runtime.call_builtin(&target[8..], &numbers);
                }
                self.runtime.call_builtin(&target[8..], &values)
            }
            Expression::Call {
                target, arguments, ..
            } => {
                if self.javascript_simplex_corner_compatibility && target == "snoise__vec3" {
                    if let [argument] = arguments.as_slice() {
                        if let Some((point, scale, seed)) =
                            javascript_noise3d_snoise_input_operands(argument)
                        {
                            let (Value::Vec(point), Value::Float(scale), Value::Int(seed)) =
                                (self.eval(point)?, self.eval(scale)?, self.eval(seed)?)
                            else {
                                return Err(type_error("noise3d simplex input operands changed"));
                            };
                            if point.len() != 3 {
                                return Err(type_error("noise3d simplex input width changed"));
                            }
                            let input = Value::Vec(
                                point
                                    .iter()
                                    .map(|component| {
                                        (f64::from(*component) * scale + f64::from(seed)) as f32
                                    })
                                    .collect(),
                            );
                            return self.invoke(target, &[input], &[None]);
                        }
                    }
                }
                let values = arguments
                    .iter()
                    .map(|argument| self.eval(argument))
                    .collect::<Result<Vec<_>, _>>()?;
                let lvalues = arguments
                    .iter()
                    .map(|argument| self.lvalue(argument).ok())
                    .collect::<Vec<_>>();
                self.invoke(target, &values, &lvalues)
            }
        }
    }

    fn call_function(
        &mut self,
        target: &str,
        arguments: &[(Value, Option<LValue>)],
    ) -> Result<Flow, VmError> {
        let values = arguments.iter().map(|(v, _)| v.clone()).collect::<Vec<_>>();
        let paths = arguments.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>();
        self.invoke_flow(target, &values, &paths)
    }

    fn convert_value(&self, value_type: &str, value: &Value) -> Result<Value, VmError> {
        if self.structs.contains_key(value_type) && matches!(value, Value::Struct(_)) {
            return Ok(value.clone());
        }
        // CPU scalar declarations and parameters hold Number values. Only
        // explicit casts and marked truncating divisions coerce these values.
        if self.cpu_number_semantics
            && matches!(value_type, "int" | "uint")
            && matches!(value, Value::Float(_))
        {
            return Ok(value.clone());
        }
        self.runtime.convert(value_type, value)
    }
    fn invoke(
        &mut self,
        target: &str,
        values: &[Value],
        lvalues: &[Option<LValue>],
    ) -> Result<Value, VmError> {
        match self.invoke_flow(target, values, lvalues)? {
            Flow::Return(value) => Ok(value),
            Flow::Next => Ok(Value::Void),
            Flow::Discard => Err(VmError::Discarded),
            Flow::Break | Flow::Continue => Err(VmError::InvalidIr {
                message: "loop flow escaped function".into(),
            }),
        }
    }
    fn invoke_flow(
        &mut self,
        target: &str,
        values: &[Value],
        lvalues: &[Option<LValue>],
    ) -> Result<Flow, VmError> {
        if self.javascript_sine_hash_random_functions.contains(target) {
            let [Value::Vec(value)] = values else {
                return Err(VmError::Arity {
                    name: target.into(),
                    expected: "one vec2".into(),
                    actual: values.len(),
                });
            };
            if value.len() != 2 {
                return Err(type_error("random__vec2 requires a two-lane vector"));
            }
            return Ok(Flow::Return(Value::Float(f64::from(
                javascript_sine_hash_random(value[0], value[1]),
            ))));
        }
        let murmur = self
            .program
            .cpu_murmur_functions
            .as_ref()
            .is_some_and(|names| names.iter().any(|name| target == format!("{name}__uint")));
        if murmur || (target == "hash_uint__uint" && self.javascript_lcg_hash_compatibility) {
            let [value] = values else {
                return Err(VmError::Arity {
                    name: target.into(),
                    expected: "one uint".into(),
                    actual: values.len(),
                });
            };
            let Value::Uint(value) = self.runtime.convert("uint", value)? else {
                return Err(type_error("uint hash requires a scalar numeric operand"));
            };
            return Ok(Flow::Return(Value::Uint(if murmur {
                canonical_hash_uint(value)
            } else {
                canonical_hash_uint_lcg(value)
            })));
        }
        if self.call_depth >= CALL_DEPTH_LIMIT {
            return Err(VmError::CallDepthLimit {
                limit: CALL_DEPTH_LIMIT,
            });
        }
        let index = *self
            .function_indices
            .get(target)
            .ok_or_else(|| VmError::UnknownFunction {
                target: target.into(),
            })?;
        if target == "pin__float" && self.float_bit_pin {
            let resolution = self
                .resolve("resolution")
                .map(|frame| &self.scopes[frame]["resolution"].value);
            if let ([Value::Float(x)], Some(Value::Vec(size))) = (values, resolution) {
                if let [width, _] = size.as_slice() {
                    // Charge the fused return. The conversion to f32 is
                    // observable even when the width makes the mask zero.
                    let bits = (*x as f32).to_bits() ^ u32::from(*width < 0.0);
                    self.tick()?;
                    return Ok(Flow::Return(Value::Float(f64::from(f32::from_bits(bits)))));
                }
            }
        }
        let function: Function = self.program.functions[index].clone();
        if values.len() != function.parameters.len() {
            return Err(VmError::Arity {
                name: target.into(),
                expected: function.parameters.len().to_string(),
                actual: values.len(),
            });
        }
        self.call_depth += 1;
        self.push();
        let mut copy_back = Vec::new();
        let setup = (|| {
            for (index, parameter) in function.parameters.iter().enumerate() {
                let value = match parameter.qualifier {
                    ParameterQualifier::In | ParameterQualifier::InOut => {
                        self.convert_value(&parameter.value_type.0, &values[index])?
                    }
                    ParameterQualifier::Out => self
                        .runtime
                        .default_value(&parameter.value_type.0, &self.structs)?,
                };
                self.define(&parameter.name, value, true)?;
                if parameter.qualifier != ParameterQualifier::In {
                    let target = lvalues[index].clone().ok_or_else(|| {
                        type_error(format!(
                            "{} parameter {} needs writable argument",
                            parameter.qualifier.qualifier_name(),
                            parameter.name
                        ))
                    })?;
                    copy_back.push((parameter.name.clone(), target));
                }
            }
            Ok::<_, VmError>(())
        })();
        if let Err(error) = setup {
            self.pop();
            self.call_depth -= 1;
            return Err(error);
        }
        // The CPU remap adapter uses integer shifts for both the last
        // vertex address and the packed loop bound (n + 1) / 2. An extra
        // iteration would read the next pair, changing the polygon.
        let zone_walk =
            target == "walkZone__int_int_vec2_bool" && function.return_type.0 == "ZoneTest";
        let saved = std::mem::replace(&mut self.integer_division, zone_walk);
        let mut flow = self.execute_many(&function.body);
        self.integer_division = saved;
        if flow.is_ok() {
            for (name, target) in copy_back {
                let value = self.scopes.last().unwrap()[&name].value.clone();
                if let Err(error) = self.write_lvalue(&target, value) {
                    flow = Err(error);
                    break;
                }
            }
        }
        if flow.is_ok() && target == "random_from_cell_3d__ivec3_uint" {
            // The pinned grain factory multiplies the uint32 hash directly as
            // a JavaScript Number. The IR's explicit float(uint) would round
            // that hash first, then amplify its error in the time field.
            if let (Some(Value::UVec(noise)), Some(Value::Float(scale))) = (
                self.scopes
                    .last()
                    .and_then(|scope| scope.get("noise"))
                    .map(|binding| &binding.value),
                self.scopes[self.root_frame]
                    .get("UINT32_TO_FLOAT")
                    .map(|binding| &binding.value),
            ) {
                if let Some(&hash) = noise.first() {
                    flow = Ok(Flow::Return(Value::Float(f64::from(hash) * scale)));
                }
            }
        }
        self.pop();
        self.call_depth -= 1;
        flow
    }

    fn lvalue(&mut self, expression: &Expression) -> Result<LValue, VmError> {
        match expression {
            Expression::Identifier { name, .. } => {
                let frame = self
                    .resolve(name)
                    .ok_or_else(|| VmError::UnknownVariable { name: name.clone() })?;
                Ok(LValue {
                    frame,
                    name: name.clone(),
                    path: Vec::new(),
                })
            }
            Expression::Member { object, field, .. } => {
                let mut path = self.lvalue(object)?;
                let value = self.read_lvalue(&path)?;
                path.path.push(if matches!(value, Value::Struct(_)) {
                    PathPart::Member(field.clone())
                } else {
                    PathPart::Swizzle(field.clone())
                });
                Ok(path)
            }
            Expression::Index { object, index, .. } => {
                let mut path = self.lvalue(object)?;
                let index = self.eval_index(index)?.as_index()?;
                path.path.push(PathPart::Index(index));
                Ok(path)
            }
            _ => Err(type_error("expression is not an lvalue")),
        }
    }
    fn read_lvalue(&self, lvalue: &LValue) -> Result<Value, VmError> {
        let binding = self
            .scopes
            .get(lvalue.frame)
            .and_then(|f| f.get(&lvalue.name))
            .ok_or_else(|| VmError::UnknownVariable {
                name: lvalue.name.clone(),
            })?;
        read_path(&binding.value, &lvalue.path)
    }
    fn write_lvalue(&mut self, lvalue: &LValue, value: Value) -> Result<(), VmError> {
        let binding = self
            .scopes
            .get_mut(lvalue.frame)
            .and_then(|f| f.get_mut(&lvalue.name))
            .ok_or_else(|| VmError::UnknownVariable {
                name: lvalue.name.clone(),
            })?;
        if !binding.writable {
            return Err(VmError::ReadOnly {
                name: lvalue.name.clone(),
            });
        }
        write_path(&mut binding.value, &lvalue.path, value)
    }
}

fn canonical_hash_uint(value: u32) -> u32 {
    let mut value = value;
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb_352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846c_a68b);
    value ^ (value >> 16)
}

fn canonical_hash_uint_lcg(value: u32) -> u32 {
    let state = value.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((state >> ((state >> 28) + 4)) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

/// The pinned authority declares two different `uint hash_uint(uint)` bodies
/// under one name: the murmur-style finalizer (filter/texture,
/// filter/spookyTicker) and the LCG-seeded xor-shift-multiply mix
/// (render/pointsEmit init, the points/* agent kernels, filter3d/flow3d
/// agent). The JavaScript CPU compiler routes the shared mangled target by
/// GLSL body, so the interpreter must too: mapping the LCG body to the murmur
/// implementation produced agent sequences the CPU port's bytes never contain.
fn is_javascript_lcg_hash_uint(function: &Function) -> bool {
    if function.name != "hash_uint" || function.mangled_name != "hash_uint__uint" {
        return false;
    }
    let mut lcg_constant = false;
    let mut murmur_constant = false;
    for statement in &function.body {
        statement.visit_expressions(&mut |expression| {
            if let Expression::Literal {
                value: serde_json::Value::Number(constant),
                ..
            } = expression
            {
                match constant.as_u64() {
                    Some(747_796_405) => lcg_constant = true,
                    Some(2_146_121_005) | Some(2_221_713_035) => murmur_constant = true,
                    _ => {}
                }
            }
        });
    }
    !murmur_constant && lcg_constant
}

// Newton's double-float arithmetic uses this exact bit round trip to
// prevent contraction. Other shaders have unrelated helpers named pin.
fn is_float_bit_pin(function: &Function) -> bool {
    fn builtin<'a>(expr: &'a Expression, expected: &str, ty: &str) -> Option<&'a Expression> {
        let Expression::Call {
            value_type,
            name,
            target,
            arguments,
        } = expr
        else {
            return None;
        };
        match arguments.as_slice() {
            [input]
                if name == expected
                    && target.strip_prefix("builtin:") == Some(expected)
                    && value_type.0 == ty =>
            {
                Some(input)
            }
            _ => None,
        }
    }

    if function.mangled_name != "pin__float"
        || function.name != "pin"
        || function.return_type.0 != "float"
    {
        return false;
    }
    let [param] = function.parameters.as_slice() else {
        return false;
    };
    let [
        Statement::Return {
            value: Some(result),
        },
    ] = function.body.as_slice()
    else {
        return false;
    };
    let Some(Expression::Binary {
        value_type,
        operator,
        left,
        right,
    }) = builtin(result, "uintBitsToFloat", "float")
    else {
        return false;
    };
    let Some(input) = builtin(left, "floatBitsToUint", "uint") else {
        return false;
    };
    let Expression::Construct {
        value_type: mask_type,
        arguments,
    } = right.as_ref()
    else {
        return false;
    };
    let [
        Expression::Binary {
            value_type: condition_type,
            operator: cmp,
            left: width,
            right: zero,
        },
    ] = arguments.as_slice()
    else {
        return false;
    };
    let Expression::Member {
        value_type: lane_type,
        object,
        field,
    } = width.as_ref()
    else {
        return false;
    };
    param.name == "x"
        && param.qualifier == ParameterQualifier::In
        && param.value_type.0 == "float"
        && value_type.0 == "uint"
        && operator == "^"
        && is_scalar_identifier(input, "x", StorageClass::Parameter)
        && mask_type.0 == "uint"
        && condition_type.0 == "bool"
        && cmp == "<"
        && is_exact_float_literal(zero, "0.0", 0.0)
        && lane_type.0 == "float"
        && field == "x"
        && matches!(object.as_ref(), Expression::Identifier {
            value_type, name, storage: StorageClass::Uniform
        } if value_type.0 == "vec2" && name == "resolution")
}

fn is_javascript_sine_hash_random(function: &Function) -> bool {
    let [parameter] = function.parameters.as_slice() else {
        return false;
    };
    if function.name != "random"
        || function.mangled_name != "random__vec2"
        || function.return_type.0 != "float"
        || parameter.name != "st"
        || parameter.value_type.0 != "vec2"
        || parameter.qualifier != ParameterQualifier::In
    {
        return false;
    }
    let [
        Statement::Return {
            value:
                Some(Expression::Call {
                    value_type: fract_type,
                    name: fract_name,
                    target: fract_target,
                    arguments: fract_arguments,
                }),
        },
    ] = function.body.as_slice()
    else {
        return false;
    };
    let [
        Expression::Binary {
            value_type: multiply_type,
            operator,
            left,
            right,
        },
    ] = fract_arguments.as_slice()
    else {
        return false;
    };
    let Expression::Call {
        value_type: sin_type,
        name: sin_name,
        target: sin_target,
        arguments: sin_arguments,
    } = left.as_ref()
    else {
        return false;
    };
    let [
        Expression::Call {
            value_type: dot_type,
            name: dot_name,
            target: dot_target,
            arguments: dot_arguments,
        },
    ] = sin_arguments.as_slice()
    else {
        return false;
    };
    let [
        Expression::Member {
            value_type: coordinate_type,
            object,
            field,
        },
        Expression::Construct {
            value_type: vector_type,
            arguments: vector_arguments,
        },
    ] = dot_arguments.as_slice()
    else {
        return false;
    };
    let Expression::Identifier {
        value_type: input_type,
        name: input_name,
        storage,
    } = object.as_ref()
    else {
        return false;
    };
    let [a, b] = vector_arguments.as_slice() else {
        return false;
    };
    fract_type.0 == "float"
        && fract_name == "fract"
        && fract_target == "builtin:fract"
        && multiply_type.0 == "float"
        && operator == "*"
        && sin_type.0 == "float"
        && sin_name == "sin"
        && sin_target == "builtin:sin"
        && dot_type.0 == "float"
        && dot_name == "dot"
        && dot_target == "builtin:dot"
        && coordinate_type.0 == "vec2"
        && field == "xy"
        && input_type.0 == "vec2"
        && input_name == "st"
        && *storage == StorageClass::Parameter
        && vector_type.0 == "vec2"
        && is_exact_float_literal(a, "12.9898", 12.9898)
        && is_exact_float_literal(b, "78.233", 78.233)
        && is_exact_float_literal(right, "43758.5453123", 43_758.545_312_3)
}

fn javascript_simplex_corner_operands(
    declaration: &VariableDefinition,
) -> Option<(&Expression, &Expression, &Expression)> {
    if declaration.name != "x0"
        || !matches!(declaration.value_type.0.as_str(), "vec2" | "vec3")
        || declaration.array_size.is_some()
    {
        return None;
    }
    let Expression::Binary {
        value_type,
        operator,
        left,
        right,
    } = declaration.initializer.as_ref()?
    else {
        return None;
    };
    let Expression::Binary {
        value_type: difference_type,
        operator: difference_operator,
        left: uv,
        right: index,
    } = left.as_ref()
    else {
        return None;
    };
    // Classic noise clamps this dot to finite bounds before the Number sum;
    // moodscape's corresponding factory uses the dot directly. Preserve both
    // source shapes while requiring the exact dot operands below.
    let dot_call = if let Expression::Call {
        value_type: clamp_type,
        name: clamp_name,
        target: clamp_target,
        arguments: clamp_arguments,
    } = right.as_ref()
    {
        if clamp_name == "min" && clamp_target == "builtin:min" {
            let [clamped, upper] = clamp_arguments.as_slice() else {
                return None;
            };
            let Expression::Call {
                value_type: limit_type,
                name: limit_name,
                target: limit_target,
                arguments: limit_arguments,
            } = clamped
            else {
                return None;
            };
            let [dot_call, lower] = limit_arguments.as_slice() else {
                return None;
            };
            let Expression::Unary {
                operator: lower_operator,
                operand: lower_operand,
                ..
            } = lower
            else {
                return None;
            };
            if clamp_type.0 != "float"
                || !is_exact_float_literal(upper, "1e38", 1e38)
                || limit_type.0 != "float"
                || limit_name != "max"
                || limit_target != "builtin:max"
                || lower_operator != "-"
                || !is_exact_float_literal(lower_operand, "1e38", 1e38)
            {
                return None;
            }
            dot_call
        } else {
            right.as_ref()
        }
    } else {
        return None;
    };
    let Expression::Call {
        value_type: dot_type,
        name,
        target,
        arguments,
    } = dot_call
    else {
        return None;
    };
    let [dot_index, swizzle] = arguments.as_slice() else {
        return None;
    };
    let Expression::Member {
        value_type: swizzle_type,
        object,
        field,
    } = swizzle
    else {
        return None;
    };
    let local = |expression: &Expression, expected_name: &str, expected_type: &str| {
        matches!(expression, Expression::Identifier { value_type, name, storage }
            if value_type.0 == expected_type && name == expected_name
                && *storage == StorageClass::Local)
    };
    let dimension = declaration.value_type.0.as_str();
    let source_matches = (dimension == "vec2" && local(uv, "uv", "vec2"))
        || matches!(uv.as_ref(), Expression::Identifier { value_type, name, storage }
            if dimension == "vec3" && value_type.0 == "vec3" && name == "v"
                && *storage == StorageClass::Parameter);
    let corner_matches = (dimension == "vec2"
        && swizzle_type.0 == "vec2"
        && field == "xx"
        && local(object, "C", "vec4"))
        || (dimension == "vec3"
            && swizzle_type.0 == "vec3"
            && field == "xxx"
            && local(object, "C", "vec2"));
    (value_type.0 == dimension
        && operator == "+"
        && difference_type.0 == dimension
        && difference_operator == "-"
        && source_matches
        && local(index, "i", dimension)
        && dot_type.0 == "float"
        && name == "dot"
        && target == "builtin:dot"
        && local(dot_index, "i", dimension)
        && corner_matches)
        .then_some((uv, index, right))
}

fn javascript_noise3d_snoise_input_operands(
    expression: &Expression,
) -> Option<(&Expression, &Expression, &Expression)> {
    let Expression::Binary {
        value_type: sum_type,
        operator: sum_operator,
        left,
        right,
    } = expression
    else {
        return None;
    };
    let Expression::Binary {
        value_type: product_type,
        operator: product_operator,
        left: point,
        right: scale,
    } = left.as_ref()
    else {
        return None;
    };
    let Expression::Construct {
        value_type: cast_type,
        arguments,
    } = right.as_ref()
    else {
        return None;
    };
    let [seed] = arguments.as_slice() else {
        return None;
    };
    (sum_type.0 == "vec3"
        && sum_operator == "+"
        && product_type.0 == "vec3"
        && product_operator == "*"
        && matches!(point.as_ref(), Expression::Identifier { value_type, name, storage }
            if value_type.0 == "vec3" && name == "p" && *storage == StorageClass::Parameter)
        && matches!(scale.as_ref(), Expression::Identifier { value_type, name, storage }
            if value_type.0 == "float" && name == "scaleN" && *storage == StorageClass::Local)
        && cast_type.0 == "float"
        && matches!(seed, Expression::Identifier { value_type, name, storage }
            if value_type.0 == "int" && name == "seed" && *storage == StorageClass::Uniform))
    .then_some((point, scale, seed))
}

fn is_scalar_identifier(
    expression: &Expression,
    expected_name: &str,
    expected_storage: StorageClass,
) -> bool {
    matches!(expression, Expression::Identifier { value_type, name, storage }
        if value_type.0 == "float" && name == expected_name && *storage == expected_storage)
}

fn javascript_stripe_edge<'a>(
    expression: &'a Expression,
    endpoint_operator: &str,
) -> Option<&'a str> {
    let Expression::Binary {
        value_type,
        operator,
        left,
        right,
    } = expression
    else {
        return None;
    };
    let Expression::Binary {
        value_type: center_type,
        operator: center_operator,
        left: half,
        right: product,
    } = left.as_ref()
    else {
        return None;
    };
    let Expression::Binary {
        value_type: product_type,
        operator: product_operator,
        left: thickness,
        right: factor,
    } = product.as_ref()
    else {
        return None;
    };
    (value_type.0 == "float"
        && operator == endpoint_operator
        && is_scalar_identifier(right, "smoothness", StorageClass::Uniform)
        && center_type.0 == "float"
        && matches!(center_operator.as_str(), "+" | "-")
        && is_exact_float_literal(half, "0.5", 0.5)
        && product_type.0 == "float"
        && product_operator == "*"
        && is_scalar_identifier(thickness, "t", StorageClass::Parameter)
        && is_exact_float_literal(factor, "0.5", 0.5))
    .then_some(center_operator)
}

fn is_javascript_stripe_smoothstep(expression: &Expression) -> bool {
    let Expression::Call {
        value_type,
        name,
        target,
        arguments,
    } = expression
    else {
        return false;
    };
    let [edge0, edge1, value] = arguments.as_slice() else {
        return false;
    };
    let Some(center_operator) = javascript_stripe_edge(edge0, "-") else {
        return false;
    };
    value_type.0 == "float"
        && name == "smoothstep"
        && target == "builtin:smoothstep"
        && javascript_stripe_edge(edge1, "+") == Some(center_operator)
        && is_scalar_identifier(value, "stripe", StorageClass::Local)
}

fn is_exact_float_literal(expression: &Expression, source: &str, value: f64) -> bool {
    matches!(
        expression,
        Expression::Literal {
            value_type,
            value: literal_value,
            source: Some(literal_source),
        } if value_type.0 == "float"
            && literal_source == source
            && literal_value.as_f64().is_some_and(|literal| literal as f32 == value as f32)
    )
}

fn javascript_sine_hash_random(x: f32, y: f32) -> f32 {
    const A: f32 = 12.9898_f32;
    const B: f32 = 78.233_f32;
    const SCALE: f32 = f32::from_bits(0x472a_ee8c);
    // The CPU oracle's dot is a fused-multiply-add chain with one f32 rounding
    // per accumulated term.
    let mut dot = 0.0_f32;
    dot = (f64::from(x) * f64::from(A) + f64::from(dot)) as f32;
    dot = (f64::from(y) * f64::from(B) + f64::from(dot)) as f32;
    let sine = f64::from(dot).sin() as f32;
    let product = f64::from(sine) * f64::from(SCALE);
    (product - product.floor()) as f32
}

trait QualifierName {
    fn qualifier_name(&self) -> &'static str;
}
impl QualifierName for ParameterQualifier {
    fn qualifier_name(&self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::InOut => "inout",
        }
    }
}
fn literal(value_type: &str, value: &serde_json::Value) -> Result<Value, VmError> {
    match value_type {
        "bool" => value.as_bool().map(Value::Bool),
        "int" => value.as_i64().map(|v| Value::Int(v as i32)),
        "uint" => value.as_u64().map(|v| Value::Uint(v as u32)),
        // The oracle's generated kernels contain the float32-rounded form of
        // every GLSL float literal (0.1375 -> 0.13750000298023224).
        "float" => value.as_f64().map(|v| Value::Float(f64::from(v as f32))),
        _ => None,
    }
    .ok_or_else(|| type_error(format!("invalid {value_type} literal {value}")))
}
/// Matches the transpiler's f32-rounded hash product: `(m0 + m1) * m2` over
/// swizzled members of the same vector (the classic hash12/hash22 tail), whose
/// float() casts the IR elides. Returns the (sum, factor) pairs per component.
fn javascript_hash_float32_operands(
    expression: &Expression,
) -> Option<Vec<(&Expression, &Expression)>> {
    fn product_of_member_sum(expression: &Expression) -> bool {
        let Expression::Binary {
            left,
            right,
            operator,
            ..
        } = expression
        else {
            return false;
        };
        if operator != "*" {
            return false;
        }
        let Expression::Binary {
            left: m0,
            right: m1,
            operator,
            ..
        } = left.as_ref()
        else {
            return false;
        };
        let is_member = |expression: &Expression| matches!(expression, Expression::Member { .. });
        operator == "+" && is_member(m0) && is_member(m1) && is_member(right)
    }
    match expression {
        Expression::Binary { left, right, .. } if product_of_member_sum(expression) => {
            Some(vec![(left.as_ref(), right.as_ref())])
        }
        Expression::Construct { arguments, .. }
            if arguments.len() >= 2 && arguments.iter().all(product_of_member_sum) =>
        {
            Some(
                arguments
                    .iter()
                    .map(|argument| match argument {
                        Expression::Binary { left, right, .. } => (left.as_ref(), right.as_ref()),
                        _ => unreachable!(),
                    })
                    .collect(),
            )
        }
        _ => None,
    }
}

fn read_index(value: &Value, index: usize) -> Result<Value, VmError> {
    match value {
        Value::Array(v) => v.get(index).cloned().ok_or(VmError::Bounds {
            index,
            length: v.len(),
        }),
        Value::Vec(v) => v
            .get(index)
            .copied()
            .map(|x| Value::Float(f64::from(x)))
            .ok_or(VmError::Bounds {
                index,
                length: v.len(),
            }),
        Value::IVec(v) => v
            .get(index)
            .copied()
            .map(Value::Int)
            .ok_or(VmError::Bounds {
                index,
                length: v.len(),
            }),
        Value::UVec(v) => v
            .get(index)
            .copied()
            .map(Value::Uint)
            .ok_or(VmError::Bounds {
                index,
                length: v.len(),
            }),
        Value::BVec(v) => v
            .get(index)
            .copied()
            .map(Value::Bool)
            .ok_or(VmError::Bounds {
                index,
                length: v.len(),
            }),
        Value::Mat { dimension, columns } => {
            if index >= *dimension {
                return Err(VmError::Bounds {
                    index,
                    length: *dimension,
                });
            }
            Ok(Value::Vec(
                columns[index * dimension..(index + 1) * dimension].to_vec(),
            ))
        }
        _ => Err(type_error(format!("cannot index {}", value.kind()))),
    }
}
fn read_path(value: &Value, path: &[PathPart]) -> Result<Value, VmError> {
    let mut value = value.clone();
    for part in path {
        match part {
            PathPart::Member(field) => value = value.member(field)?.clone(),
            PathPart::Index(index) => value = read_index(&value, *index)?,
            PathPart::Swizzle(swizzle) => value = value.read_swizzle(swizzle)?,
        }
    }
    Ok(value)
}
fn write_path(value: &mut Value, path: &[PathPart], replacement: Value) -> Result<(), VmError> {
    if path.is_empty() {
        *value = replacement;
        return Ok(());
    }
    match &path[0] {
        PathPart::Member(field) => write_path(value.member_mut(field)?, &path[1..], replacement),
        PathPart::Index(index) => {
            let mut selected = read_index(value, *index)?;
            write_path(&mut selected, &path[1..], replacement)?;
            write_index(value, *index, selected)
        }
        PathPart::Swizzle(swizzle) => {
            let mut selected = value.read_swizzle(swizzle)?;
            write_path(&mut selected, &path[1..], replacement)?;
            value.write_swizzle(swizzle, selected)
        }
    }
}

fn write_index(value: &mut Value, index: usize, replacement: Value) -> Result<(), VmError> {
    match (value, replacement) {
        (Value::Array(values), replacement) => {
            let length = values.len();
            *values
                .get_mut(index)
                .ok_or(VmError::Bounds { index, length })? = replacement;
        }
        (Value::Vec(values), Value::Float(replacement)) => {
            write_lane(values, index, replacement as f32)?
        }
        (Value::IVec(values), Value::Int(replacement)) => write_lane(values, index, replacement)?,
        (Value::UVec(values), Value::Uint(replacement)) => write_lane(values, index, replacement)?,
        (Value::BVec(values), Value::Bool(replacement)) => write_lane(values, index, replacement)?,
        (Value::Mat { dimension, columns }, Value::Vec(replacement)) => {
            if index >= *dimension {
                return Err(VmError::Bounds {
                    index,
                    length: *dimension,
                });
            }
            if replacement.len() != *dimension {
                return Err(type_error(format!(
                    "matrix column needs {} lanes, found {}",
                    dimension,
                    replacement.len()
                )));
            }
            columns[index * *dimension..(index + 1) * *dimension].copy_from_slice(&replacement);
        }
        (value, replacement) => {
            return Err(type_error(format!(
                "cannot assign {} through an index of {}",
                replacement.kind(),
                value.kind()
            )));
        }
    }
    Ok(())
}

fn write_lane<T>(values: &mut [T], index: usize, replacement: T) -> Result<(), VmError> {
    let length = values.len();
    *values
        .get_mut(index)
        .ok_or(VmError::Bounds { index, length })? = replacement;
    Ok(())
}

fn number_lane(value: &Value, lane: usize) -> Option<f64> {
    match value {
        Value::Vec(values) => values.get(lane).map(|x| f64::from(*x)),
        Value::Float(x) => Some(*x),
        Value::Int(x) => Some(f64::from(*x)),
        Value::Uint(x) => Some(f64::from(*x)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Type, shader_bundle};

    #[test]
    fn remap_index_division_uses_integer_arithmetic_before_adding_the_base() {
        use serde_json::json;
        let ir = &shader_bundle().unwrap().programs["synth/remap:remap"].ir;
        let mut vm = ShaderVm::new(ir, Runtime::new()).unwrap();
        assert!(vm.cpu_number_semantics);
        vm.push();
        vm.define(
            "table",
            Value::Array((10..16).map(Value::Int).collect()),
            true,
        )
        .unwrap();
        for (ty, a, b, expected) in [
            ("int", -3, 2, 11),
            ("int", 3, 2, 13),
            ("uint", 7, 2, 15),
            ("int", 1, 0, 12),
            ("uint", 1, 0, 12),
        ] {
            let literal = |v| json!({"kind":"literal","type":ty,"value":v});
            let index = json!({"kind":"binary","type":ty,"operator":"+","left":literal(2),
                "right":{"kind":"binary","type":ty,"operator":"/","left":literal(a),"right":literal(b)}});
            let access: Expression = serde_json::from_value(json!({
                "kind":"index","type":"int","index":index,
                "object":{"kind":"identifier","type":"int[]","name":"table","storage":"local"}
            }))
            .unwrap();
            assert_eq!(
                vm.eval(&access).unwrap(),
                Value::Int(expected),
                "{ty} {a}/{b}"
            );
            let path = vm.lvalue(&access).unwrap();
            assert_eq!(vm.read_lvalue(&path).unwrap(), Value::Int(expected));
        }
    }

    #[test]
    fn float_bit_pin_matches_interpreted_bits_and_keeps_the_execution_limits() {
        let ir = &shader_bundle().unwrap().programs["synth/newton:newton"].ir;
        let mut vm = ShaderVm::new(ir, Runtime::new()).unwrap();
        assert!(vm.float_bit_pin);
        vm.push();
        vm.define("resolution", Value::Vec(vec![8.0, 8.0]), false)
            .unwrap();
        let mut interpreted = vm.clone();
        interpreted.float_bit_pin = false;
        for width in [8.0, -8.0, -0.0] {
            for machine in [&mut vm, &mut interpreted] {
                machine
                    .write_root("resolution", Value::Vec(vec![width, 8.0]))
                    .unwrap();
            }
            for x in [
                1.0 + f64::from(f32::EPSILON) * 0.75,
                -0.0,
                f64::from(f32::from_bits(1)),
                f64::MAX,
                f64::NAN,
            ] {
                let run = |machine: &mut ShaderVm| {
                    let Value::Float(value) = machine
                        .invoke("pin__float", &[Value::Float(x)], &[None])
                        .unwrap()
                    else {
                        panic!("expected a scalar pin result")
                    };
                    value.to_bits()
                };
                assert_eq!(run(&mut vm), run(&mut interpreted));
            }
        }
        vm.statement_count = STATEMENT_LIMIT;
        assert_eq!(
            vm.invoke("pin__float", &[Value::Float(1.0)], &[None]),
            Err(VmError::StatementLimit {
                limit: STATEMENT_LIMIT
            })
        );
        vm.call_depth = CALL_DEPTH_LIMIT;
        assert_eq!(
            vm.invoke("pin__float", &[Value::Float(1.0)], &[None]),
            Err(VmError::CallDepthLimit {
                limit: CALL_DEPTH_LIMIT
            })
        );
    }

    #[test]
    fn float_bit_pin_requires_the_exact_body() {
        let programs = &shader_bundle().unwrap().programs;
        let matches = programs
            .iter()
            .filter(|(_, program)| program.ir.functions.iter().any(is_float_bit_pin))
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(matches, ["synth/newton:newton"]);
        let mut ir = programs["synth/newton:newton"].ir.clone();
        let pin = ir.functions.iter_mut().find(|f| f.name == "pin").unwrap();
        let [
            Statement::Return {
                value: Some(Expression::Call { arguments, .. }),
            },
        ] = pin.body.as_mut_slice()
        else {
            panic!("expected pin result")
        };
        let [Expression::Binary { operator, .. }] = arguments.as_mut_slice() else {
            panic!("expected pin mask")
        };
        *operator = "|".into();
        assert!(!is_float_bit_pin(pin));
    }

    #[test]
    fn grain_hash_normalization_keeps_uint32_number_precision() {
        let program = &shader_bundle().unwrap().programs["filter/grain:grain"].ir;
        let mut vm = ShaderVm::new(program, Runtime::new()).unwrap();
        vm.push();
        vm.define(
            "UINT32_TO_FLOAT",
            Value::Float(f64::from(2.328_306_4e-10_f32)),
            false,
        )
        .unwrap();
        let result = vm
            .invoke(
                "random_from_cell_3d__ivec3_uint",
                &[Value::IVec(vec![55, 63, 0]), Value::Uint(4660)],
                &[None, None],
            )
            .unwrap();
        assert_eq!(result, Value::Float(0.15156999416649342));
    }

    fn hash_uint_call(program: &ProgramIr, argument: u32) -> Result<Value, VmError> {
        let mut vm = ShaderVm::new(program, Runtime::new())?;
        vm.push();
        vm.eval(&Expression::Call {
            value_type: Type("uint".into()),
            name: "hash_uint".into(),
            target: "hash_uint__uint".into(),
            arguments: vec![Expression::Literal {
                value_type: Type("uint".into()),
                value: serde_json::json!(argument),
                source: Some(format!("{argument}u")),
            }],
        })
    }

    #[test]
    fn hash_uint_routes_by_body_lcg_kernels_use_the_lcg_finalizer() {
        // Pinned LCG values (seed * 747796405 + 2891336453, xor-shift-multiply).
        let expected = [
            (0, 129_708_002),
            (1, 2_831_084_092),
            (123_456_789, 4_272_394_698),
        ];
        for kernel in [
            "render/pointsEmit:init",
            "points/buddhabrot:agent",
            "filter3d/flow3d:agent",
        ] {
            let program = &shader_bundle().unwrap().programs[kernel].ir;
            assert!(
                is_javascript_lcg_hash_uint(
                    program
                        .functions
                        .iter()
                        .find(|function| function.mangled_name == "hash_uint__uint")
                        .unwrap()
                ),
                "{kernel} lost the LCG hash_uint body"
            );
            for (argument, value) in expected {
                assert_eq!(
                    hash_uint_call(program, argument).unwrap(),
                    Value::Uint(value),
                    "{kernel} hash_uint({argument}) left the murmur routing"
                );
            }
        }
    }

    #[test]
    fn hash_uint_routes_by_body_murmur_kernels_keep_the_finalizer() {
        // Pinned murmur values (xor-shift 16/15/16 with 0x7feb352d/0x846ca68b).
        let expected = [(0, 0), (1, 1_753_845_952), (123_456_789, 2_834_422_664)];
        let program = &shader_bundle().unwrap().programs["filter/texture:texture"].ir;
        let function = program
            .functions
            .iter()
            .find(|function| function.mangled_name == "hash_uint__uint")
            .unwrap();
        assert!(!is_javascript_lcg_hash_uint(function));
        for (argument, value) in expected {
            assert_eq!(
                hash_uint_call(program, argument).unwrap(),
                Value::Uint(value),
                "filter/texture hash_uint({argument}) left the murmur routing"
            );
        }
    }

    #[test]
    fn hash_uint_routing_is_absent_without_a_hash_uint_declaration() {
        let program = &crate::legacy_1x::edition("1").unwrap().shaders.programs["classicNoisedeck/noise:noise"].ir;
        let vm = ShaderVm::new(program, Runtime::new()).unwrap();
        assert!(!vm.javascript_lcg_hash_compatibility);
    }

    #[test]
    fn canonical_simplex_corner_defers_only_the_matched_vector_storage() {
        let program = &crate::legacy_1x::edition("1").unwrap().shaders.programs["classicNoisedeck/noise:noise"].ir;
        let function = program
            .functions
            .iter()
            .find(|f| f.name == "simplexValue")
            .unwrap();
        let mut corners = Vec::new();
        visit_declarations(&function.body, &mut |declaration| {
            if javascript_simplex_corner_operands(declaration).is_some() {
                corners.push(declaration.clone());
            }
        });
        assert_eq!(corners.len(), 1);
        let declaration = corners.pop().unwrap();
        let mut different_name = declaration.clone();
        different_name.name = "other".into();
        assert!(javascript_simplex_corner_operands(&different_name).is_none());

        for (enabled, expected_y) in [(false, 0.347_549_44), (true, 0.347_549_92)] {
            let mut vm = ShaderVm::new(program, Runtime::new()).unwrap();
            vm.set_javascript_simplex_corner_compatibility(enabled);
            vm.push();
            vm.execute(&function.body[0]).unwrap(); // Canonical C constants.
            vm.define("uv", Value::Vec(vec![50.881_943, -0.826_388_84]), true)
                .unwrap();
            vm.define("i", Value::Vec(vec![69.0, 17.0]), true).unwrap();
            vm.execute(&Statement::Declaration {
                declarations: vec![declaration.clone()],
            })
            .unwrap();
            assert_eq!(
                vm.read_root("x0").unwrap(),
                &Value::Vec(vec![0.055_881_5, expected_y])
            );
        }
    }

    #[test]
    fn moodscape_simplex_corner_has_the_same_number_precision_boundary() {
        let program = &crate::legacy_1x::edition("1").unwrap().shaders.programs["classicNoisedeck/moodscape:moodscape"].ir;
        let function = program
            .functions
            .iter()
            .find(|function| function.name == "simplexValue")
            .unwrap();
        let mut matches = 0;
        visit_declarations(&function.body, &mut |declaration| {
            if javascript_simplex_corner_operands(declaration).is_some() {
                matches += 1;
            }
        });
        assert_eq!(matches, 1);
    }

    #[test]
    fn curl_simplex3d_corner_has_the_same_number_precision_boundary() {
        let program = &shader_bundle().unwrap().programs["synth/curl:curl"].ir;
        let function = program
            .functions
            .iter()
            .find(|function| function.name == "simplex3D")
            .unwrap();
        let mut matches = 0;
        visit_declarations(&function.body, &mut |declaration| {
            if javascript_simplex_corner_operands(declaration).is_some() {
                matches += 1;
            }
        });
        assert_eq!(matches, 1);
    }

    #[test]
    fn noise3d_simplex_corner_has_the_same_number_precision_boundary() {
        let program = &crate::legacy_1x::edition("1").unwrap().shaders.programs["classicNoisedeck/noise3d:noise3d"].ir;
        let function = program
            .functions
            .iter()
            .find(|function| function.name == "snoise")
            .unwrap();
        let mut matches = 0;
        visit_declarations(&function.body, &mut |declaration| {
            if javascript_simplex_corner_operands(declaration).is_some() {
                matches += 1;
            }
        });
        assert_eq!(matches, 1);
    }

    #[test]
    fn noise3d_simplex_normal_sample_matches_cpu_number_result() {
        let program = &crate::legacy_1x::edition("1").unwrap().shaders.programs["classicNoisedeck/noise3d:noise3d"].ir;
        let mut vm = ShaderVm::new(program, Runtime::new()).unwrap();
        vm.set_javascript_simplex_corner_compatibility(true);
        vm.push();
        let result = vm
            .invoke(
                "snoise__vec3",
                &[Value::Vec(vec![
                    f32::from_bits(0x400b_863d),
                    f32::from_bits(0xbf0b_953f),
                    f32::from_bits(0x4046_66c1),
                ])],
                &[None],
            )
            .unwrap();
        assert_eq!(result, Value::Float(-0.7904361421242356));
    }

    #[test]
    fn noise3d_get_dist_keeps_number_precision_until_simplex_input_store() {
        let program = &crate::legacy_1x::edition("1").unwrap().shaders.programs["classicNoisedeck/noise3d:noise3d"].ir;
        let mut vm = ShaderVm::new(program, Runtime::new()).unwrap();
        vm.set_javascript_simplex_corner_compatibility(true);
        vm.push();
        vm.define("seed", Value::Int(1), false).unwrap();
        vm.define("scale", Value::Float(25.0), false).unwrap();
        vm.define("NOISE_TYPE", Value::Int(12), false).unwrap();
        vm.define("ridges", Value::Bool(false), false).unwrap();
        let result = vm
            .invoke(
                "getDist__vec3",
                &[Value::Vec(vec![
                    f32::from_bits(0x40c1_33ae),
                    f32::from_bits(0xc0fc_fd37),
                    f32::from_bits(0x412b_e8a4),
                ])],
                &[None],
            )
            .unwrap();
        assert_eq!(result, Value::Float(0.009771897855103812));
    }

    #[test]
    fn canonical_pattern_precision_rejects_changed_smoothstep_arguments() {
        let program = &shader_bundle().unwrap().programs["synth/pattern:pattern"].ir;
        let function = program
            .functions
            .iter()
            .find(|function| function.mangled_name == "stripes__vec2_float")
            .unwrap();
        let mut call = None;
        visit_declarations(&function.body, &mut |declaration| {
            if declaration.name == "edge1" {
                call = declaration.initializer.clone();
            }
        });
        let call = call.expect("canonical pattern edge1 initializer");
        let evaluate = |expression: &Expression, enabled| {
            let mut vm = ShaderVm::new(program, Runtime::new()).unwrap();
            vm.set_javascript_pattern_smoothstep_compatibility(enabled);
            vm.push();
            for (name, value) in [("t", 0.5), ("smoothness", 0.02), ("stripe", 0.25)] {
                vm.define(name, Value::Float(value), true).unwrap();
            }
            vm.eval(expression).unwrap()
        };
        // Scalar Number semantics (f64) now reproduce the JS smoothstep for
        // these inputs with and without the compat path.
        assert_eq!(evaluate(&call, false), Value::Float(0.5));
        assert_eq!(evaluate(&call, true), Value::Float(0.5));

        let mut changed_value = call.clone();
        let Expression::Call { arguments, .. } = &mut changed_value else {
            panic!("pattern edge1 initializer is no longer a call");
        };
        arguments[2] = Expression::Literal {
            value_type: Type("float".into()),
            value: serde_json::json!(0.25),
            source: Some("0.25".into()),
        };
        assert!(!is_javascript_stripe_smoothstep(&changed_value));
        assert_eq!(
            evaluate(&changed_value, true),
            evaluate(&changed_value, false)
        );

        let mut changed_edge = call.clone();
        let Expression::Call { arguments, .. } = &mut changed_edge else {
            unreachable!();
        };
        let Expression::Binary { operator, .. } = &mut arguments[0] else {
            panic!("pattern edge0 is no longer a binary expression");
        };
        *operator = "+".into();
        assert!(!is_javascript_stripe_smoothstep(&changed_edge));
        assert_eq!(
            evaluate(&changed_edge, true),
            evaluate(&changed_edge, false)
        );
    }

    fn visit_declarations<'a>(
        statements: &'a [Statement],
        visitor: &mut impl FnMut(&'a VariableDefinition),
    ) {
        for statement in statements {
            match statement {
                Statement::Block { body } => visit_declarations(body, visitor),
                Statement::Declaration { declarations } => {
                    for declaration in declarations {
                        visitor(declaration);
                    }
                }
                Statement::If {
                    hoisted_declarations,
                    then,
                    otherwise,
                    ..
                } => {
                    for declaration in hoisted_declarations {
                        visitor(declaration);
                    }
                    visit_declarations(std::slice::from_ref(then.as_ref()), visitor);
                    if let Some(otherwise) = otherwise {
                        visit_declarations(std::slice::from_ref(otherwise.as_ref()), visitor);
                    }
                }
                Statement::For {
                    initializer, body, ..
                } => {
                    if let Some(initializer) = initializer {
                        visit_declarations(std::slice::from_ref(initializer.as_ref()), visitor);
                    }
                    visit_declarations(std::slice::from_ref(body.as_ref()), visitor);
                }
                Statement::While { body, .. } | Statement::DoWhile { body, .. } => {
                    visit_declarations(std::slice::from_ref(body.as_ref()), visitor);
                }
                Statement::Expression { .. }
                | Statement::Return { .. }
                | Statement::Break
                | Statement::Continue
                | Statement::Discard => {}
            }
        }
    }

    fn atlas_declaration(key: &str) -> VariableDefinition {
        let program = &shader_bundle().unwrap().programs[key].ir;
        let mut found = Vec::new();
        for function in &program.functions {
            visit_declarations(&function.body, &mut |declaration| {
                if declaration.name == "z"
                    && matches!(declaration.initializer,
                    Some(Expression::Binary { ref operator, .. }) if operator == "trunc/")
                {
                    found.push(declaration.clone());
                }
            });
        }
        assert_eq!(found.len(), 1, "expected one atlas z declaration in {key}");
        found.pop().unwrap()
    }

    fn count_typed_int_divisions(value: &serde_json::Value) -> usize {
        match value {
            serde_json::Value::Array(values) => values.iter().map(count_typed_int_divisions).sum(),
            serde_json::Value::Object(fields) => {
                usize::from(
                    fields.get("kind").and_then(serde_json::Value::as_str) == Some("binary")
                        && matches!(
                            fields.get("operator").and_then(serde_json::Value::as_str),
                            Some("/" | "trunc/")
                        )
                        && fields.get("type").and_then(serde_json::Value::as_str) == Some("int"),
                ) + fields
                    .values()
                    .map(count_typed_int_divisions)
                    .sum::<usize>()
            }
            _ => 0,
        }
    }

    #[test]
    fn generated_atlas_z_declarations_mark_component_and_scalar_division() {
        for (key, component) in [
            ("synth3d/reactionDiffusion3d:simulate", true),
            ("synth3d/shape3d:precompute", false),
        ] {
            let declaration = atlas_declaration(key);
            let Some(Expression::Binary {
                operator,
                left,
                right,
                ..
            }) = declaration.initializer
            else {
                panic!("atlas z requires a binary initializer");
            };
            assert_eq!(operator, "trunc/");
            assert!(matches!(*right, Expression::Identifier { ref name, .. } if name == "volSize"));
            if component {
                assert!(matches!(*left, Expression::Member { ref field, .. } if field == "y"));
            } else {
                assert!(
                    matches!(*left, Expression::Identifier { ref name, .. } if name == "yAtlas")
                );
            }
        }
    }

    #[test]
    fn atlas_program_integer_division_inventory_is_frozen() {
        let shaders: serde_json::Value =
            serde_json::from_str(include_str!("generated/shaders.json")).unwrap();
        let programs = &shaders["programs"];
        assert_eq!(
            count_typed_int_divisions(&programs["synth3d/reactionDiffusion3d:simulate"]["ir"]),
            2
        );
        assert_eq!(
            count_typed_int_divisions(&programs["synth3d/shape3d:precompute"]["ir"]),
            1
        );
    }

    #[test]
    fn atlas_z_initializer_truncates_like_the_cpu_emitted_math_trunc() {
        let ir = &shader_bundle().unwrap().programs["synth3d/reactionDiffusion3d:simulate"].ir;
        let mut vm = ShaderVm::new(ir, Runtime::new()).unwrap();
        vm.push();
        vm.define("pixelCoord", Value::IVec(vec![0, 3]), true)
            .unwrap();
        vm.define("volSize", Value::Int(2), true).unwrap();
        let declaration = atlas_declaration("synth3d/reactionDiffusion3d:simulate");
        vm.execute(&Statement::Declaration {
            declarations: vec![declaration],
        })
        .unwrap();
        assert_eq!(vm.scopes.last().unwrap()["z"].value, Value::Float(1.0));

        vm.write_root("volSize", Value::Int(7)).unwrap();
        let unrelated = Expression::Binary {
            value_type: Type("int".into()),
            operator: "/".into(),
            left: Box::new(Expression::Identifier {
                value_type: Type("int".into()),
                name: "volSize".into(),
                storage: StorageClass::Local,
            }),
            right: Box::new(Expression::Literal {
                value_type: Type("int".into()),
                value: serde_json::json!(2),
                source: Some("2".into()),
            }),
        };
        assert_eq!(vm.eval(&unrelated).unwrap(), Value::Float(3.5));
    }

    fn random_functions() -> Vec<(&'static str, Function)> {
        shader_bundle()
            .unwrap()
            .programs
            .iter()
            .filter_map(|(key, program)| {
                program
                    .ir
                    .functions
                    .iter()
                    .find(|function| function.mangled_name == "random__vec2")
                    .cloned()
                    .map(|function| (key.as_str(), function))
            })
            .collect()
    }

    fn dot_vector_first_literal(function: &mut Function) -> &mut Expression {
        let [
            Statement::Return {
                value:
                    Some(Expression::Call {
                        arguments: fract_arguments,
                        ..
                    }),
            },
        ] = function.body.as_mut_slice()
        else {
            panic!("expected one return statement");
        };
        let [Expression::Binary { left, .. }] = fract_arguments.as_mut_slice() else {
            panic!("expected fract binary argument");
        };
        let Expression::Call {
            arguments: sin_arguments,
            ..
        } = left.as_mut()
        else {
            panic!("expected sin call");
        };
        let [
            Expression::Call {
                arguments: dot_arguments,
                ..
            },
        ] = sin_arguments.as_mut_slice()
        else {
            panic!("expected dot call");
        };
        let [_, Expression::Construct { arguments, .. }] = dot_arguments.as_mut_slice() else {
            panic!("expected dot constant vector");
        };
        &mut arguments[0]
    }

    #[test]
    fn javascript_sine_hash_fingerprint_matches_only_canonical_random_functions() {
        let functions = random_functions();
        assert_eq!(functions.len(), 5);
        let matches = functions
            .iter()
            .filter(|(_, function)| is_javascript_sine_hash_random(function))
            .map(|(key, _)| *key)
            .collect::<Vec<_>>();
        assert_eq!(
            matches,
            ["synth/cellularAutomata:caFb", "synth/mnca:mncaFb"]
        );
    }

    #[test]
    fn javascript_sine_hash_fingerprint_rejects_signature_and_dot_constant_changes() {
        let (_, function) = random_functions()
            .into_iter()
            .find(|(key, _)| *key == "synth/cellularAutomata:caFb")
            .unwrap();
        assert!(is_javascript_sine_hash_random(&function));

        let mut wrong_result = function.clone();
        wrong_result.return_type = Type("vec2".into());
        assert!(!is_javascript_sine_hash_random(&wrong_result));

        let mut wrong_parameter = function.clone();
        wrong_parameter.parameters[0].value_type = Type("vec3".into());
        assert!(!is_javascript_sine_hash_random(&wrong_parameter));

        let mut wrong_constant = function;
        *dot_vector_first_literal(&mut wrong_constant) = Expression::Literal {
            value_type: Type("float".into()),
            value: serde_json::json!(13.0),
            source: Some("13.0".into()),
        };
        assert!(!is_javascript_sine_hash_random(&wrong_constant));
    }

    #[test]
    fn nonmatching_random_targets_execute_their_ir_and_return_scalar_literals() {
        for (key, _) in random_functions()
            .into_iter()
            .filter(|(_, function)| !is_javascript_sine_hash_random(function))
        {
            let mut ir = shader_bundle().unwrap().programs[key].ir.clone();
            let function = ir
                .functions
                .iter_mut()
                .find(|function| function.mangled_name == "random__vec2")
                .unwrap();
            function.body = vec![Statement::Return {
                value: Some(Expression::Literal {
                    value_type: Type("float".into()),
                    value: serde_json::json!(0.375),
                    source: Some("0.375".into()),
                }),
            }];

            let mut vm = ShaderVm::new(&ir, Runtime::new()).unwrap();
            assert_eq!(
                vm.invoke("random__vec2", &[Value::Vec(vec![4.25, -1.5])], &[None])
                    .unwrap(),
                Value::Float(0.375),
                "{key} should execute its IR body"
            );
        }
    }

    #[test]
    fn javascript_sine_hash_has_literal_js_scalar_result() {
        let expected_bits = 0x3e2c_a623;
        assert_eq!(
            javascript_sine_hash_random(1.5, 1.5).to_bits(),
            expected_bits
        );

        let ir = &shader_bundle().unwrap().programs["synth/cellularAutomata:caFb"].ir;
        let mut vm = ShaderVm::new(ir, Runtime::new()).unwrap();
        let Value::Float(result) = vm
            .invoke("random__vec2", &[Value::Vec(vec![1.5, 1.5])], &[None])
            .unwrap()
        else {
            panic!("random__vec2 should return a scalar float");
        };
        // Scalar floats are Numbers (f64); the compat helper's f32 reference
        // must round-trip through the widened storage unchanged.
        assert_eq!((result as f32).to_bits(), expected_bits);
    }

    #[test]
    fn navier_shared_hash_matches_the_integer_oracle() {
        let ir = &shader_bundle().unwrap().programs["synth/navierStokes:nsSplat"].ir;
        let mut vm = ShaderVm::new(ir, Runtime::new()).unwrap();
        vm.push();
        for (index, hash, random) in [
            (0, 1583546800, 0.3686981797218323),
            (1, 2979142878, 0.6936357021331787),
            (35, 1289598397, 0.30025798082351685),
        ] {
            let args = [Value::Uint(1), Value::Uint(index)];
            assert_eq!(
                vm.invoke("nm_rand_u32__uint_uint", &args, &[None, None])
                    .unwrap(),
                Value::Uint(hash)
            );
            assert_eq!(
                vm.invoke("nm_rand_f32__uint_uint", &args, &[None, None])
                    .unwrap(),
                Value::Float(random)
            );
        }
    }

    #[test]
    fn legacy_navier_hash_targets_remain_normal_ir_functions() {
        let ir =
            &crate::legacy_1x::edition("1").unwrap().shaders.programs["synth/navierStokes:nsSplat"]
                .ir;
        let mut vm = ShaderVm::new(ir, Runtime::new()).unwrap();
        vm.program
            .functions
            .iter_mut()
            .find(|function| function.mangled_name == "hash11__float")
            .unwrap()
            .body = vec![Statement::Return {
            value: Some(Expression::Literal {
                value_type: Type("float".into()),
                value: serde_json::json!(0.125),
                source: Some("0.125".into()),
            }),
        }];
        vm.program
            .functions
            .iter_mut()
            .find(|function| function.mangled_name == "hash22__vec2")
            .unwrap()
            .body = vec![Statement::Return {
            value: Some(Expression::Construct {
                value_type: Type("vec2".into()),
                arguments: vec![
                    Expression::Literal {
                        value_type: Type("float".into()),
                        value: serde_json::json!(0.25),
                        source: Some("0.25".into()),
                    },
                    Expression::Literal {
                        value_type: Type("float".into()),
                        value: serde_json::json!(0.75),
                        source: Some("0.75".into()),
                    },
                ],
            }),
        }];
        assert_eq!(
            vm.invoke("hash11__float", &[Value::Float(1.0)], &[None])
                .unwrap(),
            Value::Float(0.125)
        );
        assert_eq!(
            vm.invoke("hash22__vec2", &[Value::Vec(vec![1.0, 1.0])], &[None])
                .unwrap(),
            Value::Vec(vec![0.25, 0.75])
        );
    }
}
