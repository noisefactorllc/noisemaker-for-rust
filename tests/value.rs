use std::collections::BTreeMap;

use noisemaker_cpu::{Value, VmError};

#[test]
fn values_store_float_lanes_at_f32_boundaries_and_copy_by_value() {
    let value = Value::float_vector([1.0_f64 / 3.0, 2.0]);
    assert_eq!(
        value.float_lanes().unwrap()[0].to_bits(),
        (1.0_f32 / 3.0).to_bits()
    );

    let mut copy = value.clone();
    copy.write_swizzle("x", Value::Float(9.0)).unwrap();
    // Lane reads widen the exact f32 value into the f64 Number storage.
    assert_eq!(
        value.read_swizzle("x").unwrap(),
        Value::Float(f64::from(1.0_f32 / 3.0))
    );
    assert_eq!(copy.read_swizzle("xy").unwrap(), Value::Vec(vec![9.0, 2.0]));
}

#[test]
fn swizzles_arrays_structs_and_samplers_remain_typed() {
    let mut value = Value::Vec(vec![1.0, 2.0, 3.0, 4.0]);
    assert_eq!(
        value.read_swizzle("bgra").unwrap(),
        Value::Vec(vec![3.0, 2.0, 1.0, 4.0])
    );
    value
        .write_swizzle("yz", Value::Vec(vec![8.0, 9.0]))
        .unwrap();
    assert_eq!(value, Value::Vec(vec![1.0, 8.0, 9.0, 4.0]));

    let array = Value::Array(vec![Value::Int(7), Value::Int(8)]);
    assert_eq!(array.index(1).unwrap(), &Value::Int(8));
    let structure = Value::Struct(BTreeMap::from([("field".into(), Value::Uint(5))]));
    assert_eq!(structure.member("field").unwrap(), &Value::Uint(5));
    assert_eq!(Value::Sampler(3), Value::Sampler(3));
}

#[test]
fn scalar_floats_keep_f64_precision_while_vector_lanes_round_to_f32() {
    // Scalar Numbers stay lossless; only a vector store rounds, and the
    // widened lane reads back as the exact f32, not the original f64.
    let scalar = Value::Float(0.1_f64);
    assert_eq!(scalar, Value::Float(0.1_f64));
    let lanes = Value::float_vector([0.1_f64]);
    assert_eq!(lanes.float_lanes().unwrap()[0].to_bits(), 0.1_f32.to_bits());
    assert_ne!(lanes.read_swizzle("x").unwrap(), scalar);

    // A single-lane swizzle reads back as a scalar, a multi-lane one as a Vec.
    assert_eq!(
        lanes.read_swizzle("x").unwrap(),
        Value::Float(f64::from(0.1_f32))
    );
    assert_eq!(
        lanes.read_swizzle("xx").unwrap(),
        Value::Vec(vec![0.1_f32; 2])
    );

    // Subnormals and signs survive the f64 -> f32 store unchanged.
    let edge = Value::float_vector([f32::from_bits(1) as f64, -0.0_f64]);
    assert_eq!(edge.float_lanes().unwrap()[0].to_bits(), 1);
    assert_eq!(
        edge.float_lanes().unwrap()[1].to_bits(),
        (-0.0_f32).to_bits()
    );
}

#[test]
fn swizzle_writes_apply_in_order_and_reject_width_mismatch() {
    // Repeated components assign left to right, so "xx" = (5, 6) ends on the
    // last component rather than the first. (The VM's IR validation rejects
    // duplicate-component lvalues, so this is the helper's own contract.)
    let mut aliased = Value::Vec(vec![1.0, 2.0, 3.0, 4.0]);
    aliased
        .write_swizzle("xx", Value::Vec(vec![5.0, 6.0]))
        .unwrap();
    assert_eq!(aliased, Value::Vec(vec![6.0, 2.0, 3.0, 4.0]));

    // Distinct components are independent, and a scalar fills every lane.
    let mut both = Value::Vec(vec![1.0, 2.0, 3.0, 4.0]);
    both.write_swizzle("xz", Value::Vec(vec![5.0, 6.0]))
        .unwrap();
    assert_eq!(both, Value::Vec(vec![5.0, 2.0, 6.0, 4.0]));
    let mut broadcast = Value::Vec(vec![1.0, 2.0, 3.0, 4.0]);
    broadcast.write_swizzle("zw", Value::Float(7.0)).unwrap();
    assert_eq!(broadcast, Value::Vec(vec![1.0, 2.0, 7.0, 7.0]));

    // Width mismatch is a type error, and an out-of-range component is Bounds.
    let mut two = Value::Vec(vec![1.0, 2.0]);
    assert!(matches!(
        two.write_swizzle("x", Value::Vec(vec![1.0, 2.0])),
        Err(VmError::Type { .. })
    ));
    assert!(matches!(
        two.write_swizzle("xyz", Value::Float(0.0)),
        Err(VmError::Bounds { .. })
    ));
    // A rejected write leaves the vector untouched.
    assert_eq!(two, Value::Vec(vec![1.0, 2.0]));
}

#[test]
fn invalid_value_access_is_a_typed_error() {
    assert!(matches!(
        Value::Bool(true).read_swizzle("x"),
        Err(VmError::Type { .. })
    ));
    assert!(matches!(
        Value::Vec(vec![1.0, 2.0]).read_swizzle("z"),
        Err(VmError::Bounds { .. })
    ));
    assert!(matches!(Value::Int(1).index(0), Err(VmError::Type { .. })));
}
