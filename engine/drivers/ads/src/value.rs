//! What the bytes of a variable are, and how that becomes a tag value of a dtype. Pure: vectors `ads/values`.
//!
//! The rules (D-383):
//! - the PLC's own data type says what the bytes are (BOOL, INT, UDINT, REAL, STRING ...); an address by index group
//!   and offset has only the tag's dtype to go by, so the bytes are read as that dtype, little endian;
//! - an integer reads as any integer or float dtype when it fits (`bad_decode` when it does not), a REAL or LREAL as a
//!   float dtype, or as an integer dtype when it has no fraction;
//! - `bool`: a BOOL as it is, an integer is true when it is not 0, a bit of an integer (`MAIN.w.3`) is that bit;
//! - `string`: the text up to the first zero byte (UTF-8, or Latin-1 when it is not valid UTF-8; a WSTRING is UTF-16);
//!   a number as its decimal digits;
//! - a REAL that is not a number (NaN, infinity) is `bad_decode`.

use opencap_core::value::{Quality, Value};

use crate::symbols::adst;

/// A decoded variable before it is made a tag value.
#[derive(Debug, Clone, PartialEq)]
pub enum Raw {
    Bool(bool),
    Int(i128),
    Float(f64),
    Text(String),
}

/// Why a value is not a tag value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub quality: Quality,
    pub reason: String,
}

fn rejected(reason: impl Into<String>) -> Rejected {
    Rejected { quality: Quality::BadDecode, reason: reason.into() }
}

/// The width in bytes of a dtype that is read from an index group and offset; strings have no fixed width.
pub fn dtype_width(dtype: &str) -> Option<usize> {
    match dtype {
        "bool" => Some(1),
        "int16" | "uint16" => Some(2),
        "int32" | "uint32" | "float32" => Some(4),
        "int64" | "uint64" | "float64" => Some(8),
        _ => None,
    }
}

fn latin1_or_utf8(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|c| char::from(*c)).collect(),
    }
}

fn text_of(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    latin1_or_utf8(&bytes[..end])
}

fn wide_text_of(bytes: &[u8]) -> String {
    let units: Vec<u16> =
        bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
    String::from_utf16_lossy(&units)
}

/// The value of a variable whose ADS data type is known.
pub fn raw_of_base(base: u32, bytes: &[u8]) -> Result<Raw, Rejected> {
    let need = |n: usize| {
        if bytes.len() < n {
            Err(rejected(format!("the device sent {} bytes, the type needs {n}", bytes.len())))
        } else {
            Ok(())
        }
    };
    let int = |v: i128| Ok(Raw::Int(v));
    match base {
        adst::BIT => {
            need(1)?;
            Ok(Raw::Bool(bytes[0] != 0))
        }
        adst::INT8 => {
            need(1)?;
            int(i128::from(bytes[0] as i8))
        }
        adst::UINT8 => {
            need(1)?;
            int(i128::from(bytes[0]))
        }
        adst::INT16 => {
            need(2)?;
            int(i128::from(i16::from_le_bytes([bytes[0], bytes[1]])))
        }
        adst::UINT16 => {
            need(2)?;
            int(i128::from(u16::from_le_bytes([bytes[0], bytes[1]])))
        }
        adst::INT32 => {
            need(4)?;
            int(i128::from(i32::from_le_bytes(bytes[..4].try_into().expect("4 bytes"))))
        }
        adst::UINT32 => {
            need(4)?;
            int(i128::from(u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes"))))
        }
        adst::INT64 => {
            need(8)?;
            int(i128::from(i64::from_le_bytes(bytes[..8].try_into().expect("8 bytes"))))
        }
        adst::UINT64 => {
            need(8)?;
            int(i128::from(u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes"))))
        }
        adst::REAL32 => {
            need(4)?;
            finite(f64::from(f32::from_le_bytes(bytes[..4].try_into().expect("4 bytes"))))
        }
        adst::REAL64 => {
            need(8)?;
            finite(f64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")))
        }
        adst::STRING => Ok(Raw::Text(text_of(bytes))),
        adst::WSTRING => Ok(Raw::Text(wide_text_of(bytes))),
        adst::REAL80 => Err(rejected("a REAL80 (80 bit) value is not supported")),
        other => Err(rejected(format!("the ADS data type {other} is not a plain value"))),
    }
}

fn finite(f: f64) -> Result<Raw, Rejected> {
    if f.is_finite() {
        Ok(Raw::Float(f))
    } else {
        Err(rejected("the value is not a finite number"))
    }
}

/// The bytes read from an index group and offset, as the tag's dtype.
pub fn raw_of_dtype(dtype: &str, bytes: &[u8]) -> Result<Raw, Rejected> {
    let base = match dtype {
        "bool" => adst::BIT,
        "int16" => adst::INT16,
        "uint16" => adst::UINT16,
        "int32" => adst::INT32,
        "uint32" => adst::UINT32,
        "int64" => adst::INT64,
        "uint64" => adst::UINT64,
        "float32" => adst::REAL32,
        "float64" => adst::REAL64,
        "string" => adst::STRING,
        other => return Err(rejected(format!("unknown dtype {other}"))),
    };
    raw_of_base(base, bytes)
}

fn fits(n: i128, lo: i128, hi: i128, dtype: &str) -> Result<Value, Rejected> {
    if (lo..=hi).contains(&n) {
        Ok(if n >= 0 { Value::from_u64(n as u64) } else { Value::Int(n as i64) })
    } else {
        Err(rejected(format!("{n} does not fit {dtype}")))
    }
}

/// `raw` as a value of `dtype`. `bit` picks one bit of an integer first.
pub fn decode(raw: &Raw, dtype: &str, bit: Option<u8>) -> Result<Value, Rejected> {
    let raw = match (bit, raw) {
        (None, r) => r.clone(),
        (Some(b), Raw::Int(n)) => {
            if b >= 64 {
                return Err(rejected("a bit number is 0 to 63"));
            }
            Raw::Int((n >> b) & 1)
        }
        (Some(_), Raw::Bool(_)) => return Err(rejected("a BOOL has no bits")),
        (Some(_), _) => return Err(rejected("a bit can be taken only from an integer")),
    };
    match dtype {
        "bool" => match raw {
            Raw::Bool(b) => Ok(Value::Bool(b)),
            Raw::Int(n) => Ok(Value::Bool(n != 0)),
            Raw::Float(_) | Raw::Text(_) => Err(rejected("only an integer or a BOOL reads as bool")),
        },
        "string" => Ok(Value::Str(match raw {
            Raw::Text(t) => t,
            Raw::Bool(b) => b.to_string(),
            Raw::Int(n) => n.to_string(),
            Raw::Float(f) => opencap_core::pyfmt::py_float_repr(f),
        })),
        "float32" | "float64" => match raw {
            Raw::Float(f) => Ok(Value::Float(f)),
            Raw::Int(n) => Ok(Value::Float(n as f64)),
            Raw::Bool(b) => Ok(Value::Float(f64::from(u8::from(b)))),
            Raw::Text(_) => Err(rejected("text does not read as a number")),
        },
        int_dtype => {
            let (lo, hi) = match int_dtype {
                "int16" => (i128::from(i16::MIN), i128::from(i16::MAX)),
                "uint16" => (0, i128::from(u16::MAX)),
                "int32" => (i128::from(i32::MIN), i128::from(i32::MAX)),
                "uint32" => (0, i128::from(u32::MAX)),
                "int64" => (i128::from(i64::MIN), i128::from(i64::MAX)),
                "uint64" => (0, i128::from(u64::MAX)),
                other => return Err(rejected(format!("unknown dtype {other}"))),
            };
            match raw {
                Raw::Int(n) => fits(n, lo, hi, int_dtype),
                Raw::Bool(b) => fits(i128::from(b), lo, hi, int_dtype),
                Raw::Float(f) if f.fract() == 0.0 && f.abs() < 1e30 => fits(f as i128, lo, hi, int_dtype),
                Raw::Float(f) => Err(rejected(format!("{f} has a fraction and does not read as {int_dtype}"))),
                Raw::Text(_) => Err(rejected("text does not read as a number")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plc_types_decode() {
        assert_eq!(raw_of_base(adst::BIT, &[1]), Ok(Raw::Bool(true)));
        assert_eq!(raw_of_base(adst::INT16, &[0xFE, 0xFF]), Ok(Raw::Int(-2)));
        assert_eq!(raw_of_base(adst::UINT32, &[0xFF; 4]), Ok(Raw::Int(4_294_967_295)));
        assert_eq!(raw_of_base(adst::REAL32, &1.5f32.to_le_bytes()), Ok(Raw::Float(1.5)));
        assert_eq!(raw_of_base(adst::REAL64, &(-0.25f64).to_le_bytes()), Ok(Raw::Float(-0.25)));
        assert_eq!(raw_of_base(adst::STRING, b"Hello\0junk\0"), Ok(Raw::Text("Hello".into())));
        assert_eq!(raw_of_base(adst::STRING, b"caf\xe9\0"), Ok(Raw::Text("caf\u{e9}".into())), "Latin-1");
        assert_eq!(raw_of_base(adst::WSTRING, &[b'H', 0, b'i', 0, 0, 0, b'x', 0]), Ok(Raw::Text("Hi".into())));
        assert!(raw_of_base(adst::INT32, &[1, 2]).is_err());
        assert!(raw_of_base(adst::REAL32, &f32::NAN.to_le_bytes()).is_err());
        assert!(raw_of_base(adst::REAL80, &[0; 10]).is_err());
        assert!(raw_of_base(adst::BIGTYPE, &[0; 4]).is_err());
    }

    #[test]
    fn dtypes_fit_or_are_rejected() {
        let v = |raw: &Raw, dtype: &str| decode(raw, dtype, None);
        assert_eq!(v(&Raw::Int(300), "uint16"), Ok(Value::Int(300)));
        assert!(v(&Raw::Int(70_000), "uint16").is_err());
        assert!(v(&Raw::Int(-1), "uint32").is_err());
        assert_eq!(v(&Raw::Int(u64::MAX as i128), "uint64"), Ok(Value::UInt(u64::MAX)));
        assert_eq!(v(&Raw::Float(2.0), "int32"), Ok(Value::Int(2)));
        assert!(v(&Raw::Float(2.5), "int32").is_err());
        assert_eq!(v(&Raw::Int(7), "float32"), Ok(Value::Float(7.0)));
        assert_eq!(v(&Raw::Int(2), "bool"), Ok(Value::Bool(true)));
        assert_eq!(v(&Raw::Bool(false), "bool"), Ok(Value::Bool(false)));
        assert!(v(&Raw::Float(1.0), "bool").is_err());
        assert_eq!(v(&Raw::Int(-5), "string"), Ok(Value::Str("-5".into())));
        assert_eq!(v(&Raw::Text("a".into()), "string"), Ok(Value::Str("a".into())));
        assert!(v(&Raw::Text("5".into()), "int16").is_err());
    }

    #[test]
    fn a_bit_of_an_integer() {
        assert_eq!(decode(&Raw::Int(0b1000), "bool", Some(3)), Ok(Value::Bool(true)));
        assert_eq!(decode(&Raw::Int(0b1000), "bool", Some(2)), Ok(Value::Bool(false)));
        assert_eq!(decode(&Raw::Int(0b1000), "uint16", Some(3)), Ok(Value::Int(1)));
        assert!(decode(&Raw::Float(1.0), "bool", Some(0)).is_err());
        assert!(decode(&Raw::Bool(true), "bool", Some(0)).is_err());
    }

    #[test]
    fn index_group_reads_follow_the_dtype() {
        assert_eq!(dtype_width("int64"), Some(8));
        assert_eq!(dtype_width("string"), None);
        assert_eq!(raw_of_dtype("uint16", &[0x34, 0x12]), Ok(Raw::Int(0x1234)));
        assert_eq!(raw_of_dtype("float32", &2.5f32.to_le_bytes()), Ok(Raw::Float(2.5)));
        assert_eq!(raw_of_dtype("bool", &[0]), Ok(Raw::Bool(false)));
        assert!(raw_of_dtype("complex", &[0]).is_err());
    }
}
