//! Values read from the controller turned into the configured dtype (Python `decode_block`,
//! `ab_pccc.coerce_value`): integers wrap to the dtype's width, `.n` bits are taken from the
//! integer, a missing or unusable value is a per-tag `DecodeError` and nothing else.
//!
//! The dtypes of D-470 do not wrap, they are checked ([`coerce_new`]): `int8` / `uint8` take a value that fits 8
//! bits (a SINT reads as `uint8` and a USINT as `int8` by their bits), `bcd16` / `bcd32` read the 16 or 32 bits of an
//! integer as packed BCD, and `date` reads a LINT as microseconds since 1970-01-01 UTC (the controller's wall clock
//! and LDT format). Anything else is a decode error.

use indexmap::IndexMap;

use opencap_core::config::DType;
use opencap_core::dtypes::{bcd_decode, date_value, from_unix_millis};
use opencap_core::pyfmt::py_float_repr;
use opencap_core::value::Value;

use crate::plan::LogixBlock;

/// Per-tag decode failure (Python `DecodeError`); the driver maps it to `bad_decode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "bool",
        Value::Int(_) | Value::UInt(_) => "int",
        Value::Float(_) => "float",
        Value::Str(_) => "str",
        Value::List(_) => "list",
    }
}

/// An integer (or bool, as in Python) as a 128-bit number.
fn as_int(v: &Value) -> Option<i128> {
    match v {
        Value::Bool(b) => Some(*b as i128),
        Value::Int(i) => Some(*i as i128),
        Value::UInt(u) => Some(*u as i128),
        _ => None,
    }
}

fn int_bits(dtype: DType) -> Option<(u32, bool)> {
    Some(match dtype {
        DType::Int16 => (16, true),
        DType::Uint16 => (16, false),
        DType::Int32 => (32, true),
        DType::Uint32 => (32, false),
        DType::Int64 => (64, true),
        DType::Uint64 => (64, false),
        _ => return None,
    })
}

/// The dtypes of D-470 from a raw integer: never wrapped, a value that is not one is an error.
fn coerce_new(raw: &Value, dtype: DType) -> Result<Value, String> {
    let n = match raw {
        Value::Float(f) => {
            return Err(format!("float value {} for dtype {}", py_float_repr(*f), dtype.as_str()));
        }
        other => as_int(other).ok_or_else(|| format!("expected an integer, got {}", type_name(other)))?,
    };
    // the bits of an integer of `bits` width, whichever way the controller signs it
    let pattern = |bits: u32| -> Result<u64, String> {
        if n < -(1i128 << (bits - 1)) || n >= (1i128 << bits) {
            return Err(format!("{n} does not fit {bits} bits (dtype {})", dtype.as_str()));
        }
        Ok((n & ((1i128 << bits) - 1)) as u64)
    };
    match dtype {
        DType::Int8 => Ok(Value::Int(i64::from(pattern(8)? as u8 as i8))),
        DType::Uint8 => Ok(Value::Int(pattern(8)? as i64)),
        DType::Bcd16 => bcd_decode(pattern(16)?, 4).map(Value::from_u64),
        DType::Bcd32 => bcd_decode(pattern(32)?, 8).map(Value::from_u64),
        DType::Date => i64::try_from(n)
            .ok()
            .and_then(|us| from_unix_millis(us.div_euclid(1000)))
            .map(date_value)
            .ok_or_else(|| format!("{n} is not a time in microseconds since 1970-01-01 UTC")),
        other => Err(format!("dtype {} is not one of the checked dtypes", other.as_str())),
    }
}

/// Convert a raw value to the configured dtype (Python `coerce_value`).
pub fn coerce_value(raw: &Value, dtype: DType) -> Result<Value, String> {
    if matches!(dtype, DType::Int8 | DType::Uint8 | DType::Bcd16 | DType::Bcd32 | DType::Date) {
        if matches!(raw, Value::Str(_) | Value::List(_)) {
            return Err(format!("expected a number, got {}", type_name(raw)));
        }
        return coerce_new(raw, dtype);
    }
    if dtype == DType::String {
        return match raw {
            Value::Str(_) => Ok(raw.clone()),
            other => Err(format!("expected a string, got {}", type_name(other))),
        };
    }
    if matches!(raw, Value::Str(_) | Value::List(_)) {
        return Err(format!("expected a number, got {}", type_name(raw)));
    }
    match dtype {
        DType::Bool => Ok(Value::Bool(match raw {
            Value::Float(f) => *f != 0.0, // NaN is true, as in Python
            other => as_int(other).unwrap_or(0) != 0,
        })),
        DType::Float32 | DType::Float64 => Ok(Value::Float(match raw {
            Value::Float(f) => *f,
            Value::UInt(u) => *u as f64,
            other => as_int(other).unwrap_or(0) as f64,
        })),
        _ => {
            if let Value::Float(f) = raw {
                return Err(format!("float value {} for integer dtype {}", py_float_repr(*f), dtype.as_str()));
            }
            let (bits, signed) = int_bits(dtype).expect("an integer dtype");
            let mut v = as_int(raw).unwrap_or(0) & ((1i128 << bits) - 1);
            if signed && v >= 1i128 << (bits - 1) {
                v -= 1i128 << bits;
            }
            Ok(i64::try_from(v).map(Value::Int).unwrap_or_else(|_| Value::UInt(v as u64)))
        }
    }
}

/// Decode what `plc.read(*names)` returned, aligned with `block.reads`: `values[i]` is the
/// value of name `i`, `None` when the controller gave none (or `values` is `None`). Output is
/// keyed by tag name in name order.
pub fn decode_block(
    block: &LogixBlock,
    values: Option<&[Option<Value>]>,
) -> IndexMap<String, Result<Value, DecodeError>> {
    let seq = values.unwrap_or(&[]);
    let mut out = IndexMap::new();
    for item in &block.items {
        let name = &block.reads[item.index].name;
        let Some(raw) = seq.get(item.index).and_then(|v| v.as_ref()) else {
            out.insert(item.tag.clone(), Err(DecodeError(format!("{name}: no value in reply"))));
            continue;
        };
        let result = (|| {
            let raw = match item.bit {
                Some(bit) => match as_int(raw) {
                    // Python ints are unbounded: a bit above the value's width is its sign bit
                    Some(i) => Value::Bool((i >> bit.min(126)) & 1 == 1),
                    None => return Err(format!("expected an integer for a bit, got {}", type_name(raw))),
                },
                None => raw.clone(),
            };
            coerce_value(&raw, item.dtype)
        })();
        out.insert(item.tag.clone(), result.map_err(|e| DecodeError(format!("{name}: {}: {e}", item.tag))));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_wrap_to_the_dtype() {
        assert_eq!(coerce_value(&Value::Int(65535), DType::Int16), Ok(Value::Int(-1)));
        assert_eq!(coerce_value(&Value::Int(-1), DType::Uint64), Ok(Value::UInt(u64::MAX)));
        assert_eq!(coerce_value(&Value::UInt(u64::MAX), DType::Int64), Ok(Value::Int(-1)));
        assert_eq!(coerce_value(&Value::Bool(true), DType::Float32), Ok(Value::Float(1.0)));
        assert!(coerce_value(&Value::Float(1.5), DType::Int16).unwrap_err().contains("float value 1.5"));
    }

    #[test]
    fn eight_bit_dtypes_take_what_fits_eight_bits_and_never_wrap_a_wider_value() {
        let c = |n: i64, d: DType| coerce_value(&Value::Int(n), d);
        assert_eq!(c(-128, DType::Int8), Ok(Value::Int(-128)));
        assert_eq!(c(127, DType::Int8), Ok(Value::Int(127)));
        assert_eq!(c(255, DType::Uint8), Ok(Value::Int(255)));
        // the same 8 bits with the other sign: a SINT -1 as uint8, a USINT 200 as int8
        assert_eq!(c(-1, DType::Uint8), Ok(Value::Int(255)));
        assert_eq!(c(200, DType::Int8), Ok(Value::Int(-56)));
        for (n, d) in [(256, DType::Uint8), (300, DType::Int8), (-129, DType::Int8), (-129, DType::Uint8)] {
            assert!(c(n, d).unwrap_err().contains("does not fit 8 bits"), "{n} {}", d.as_str());
        }
        assert!(coerce_value(&Value::Float(1.0), DType::Int8).unwrap_err().contains("float value 1.0"));
        assert!(coerce_value(&Value::Str("x".into()), DType::Uint8).unwrap_err().contains("expected a number"));
    }

    #[test]
    fn bcd_reads_the_bits_of_an_int_or_dint() {
        let c = |n: i64, d: DType| coerce_value(&Value::Int(n), d);
        assert_eq!(c(0x1234, DType::Bcd16), Ok(Value::Int(1234)));
        assert_eq!(c(0, DType::Bcd16), Ok(Value::Int(0)));
        // an INT holding 0x9999 is negative in the controller
        assert_eq!(c(i64::from(0x9999u16 as i16), DType::Bcd16), Ok(Value::Int(9999)));
        assert_eq!(c(0x1234_5678, DType::Bcd32), Ok(Value::Int(12_345_678)));
        assert_eq!(c(i64::from(0x9999_9999u32 as i32), DType::Bcd32), Ok(Value::Int(99_999_999)));
        assert!(c(0x12A4, DType::Bcd16).unwrap_err().contains("0x12A4 is not BCD"));
        assert!(c(0x1234_567F, DType::Bcd32).unwrap_err().contains("is not BCD"));
        assert!(c(0x1_0000, DType::Bcd16).unwrap_err().contains("does not fit 16 bits"));
        assert!(c(1 << 32, DType::Bcd32).unwrap_err().contains("does not fit 32 bits"));
    }

    #[test]
    fn a_date_is_a_lint_of_microseconds_since_1970_utc() {
        let c = |n: i64| coerce_value(&Value::Int(n), DType::Date);
        assert_eq!(c(0), Ok(Value::Str("1970-01-01T00:00:00.000Z".into())));
        assert_eq!(c(1_794_824_100_123_456), Ok(Value::Str("2026-11-16T10:15:00.123Z".into())));
        assert_eq!(c(-1), Ok(Value::Str("1969-12-31T23:59:59.999Z".into())));
        assert!(c(i64::MAX).unwrap_err().contains("is not a time"));
        assert!(coerce_value(&Value::UInt(u64::MAX), DType::Date).unwrap_err().contains("is not a time"));
        assert!(coerce_value(&Value::Float(1.5), DType::Date).unwrap_err().contains("float value"));
    }
}
