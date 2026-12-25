use std::{borrow::Cow, ops::Deref};

use serde::{Serialize, de::DeserializeOwned};

use crate::{Columns, Error, Result, Value};

/// Value that can be bound to a statement parameter.
pub trait Encode {
    fn encode(&self) -> Value;
}

/// Value that can be read from a result column.
pub trait Decode: Sized {
    fn decode(value: Value) -> Result<Self>;
}

fn mismatch<T>(expected: &str, got: &Value) -> Result<T> {
    Err(Error::Decode(format!("expected {expected}, got {got:?}")))
}

macro_rules! int_codec {
    ($($t:ty),*) => {$(
        impl Encode for $t {
            fn encode(&self) -> Value {
                Value::Integer(*self as i64)
            }
        }

        impl Decode for $t {
            fn decode(value: Value) -> Result<Self> {
                match value {
                    Value::Integer(i) => <$t>::try_from(i)
                        .map_err(|_| Error::Decode("integer out of range".into())),
                    other => mismatch("integer", &other),
                }
            }
        }
    )*};
}

int_codec!(i8, i16, i32, i64, u8, u16, u32, u64, isize, usize);

impl Encode for bool {
    fn encode(&self) -> Value {
        Value::Integer(i64::from(*self))
    }
}

impl Decode for bool {
    fn decode(value: Value) -> Result<Self> {
        match value {
            Value::Integer(i) => Ok(i != 0),
            other => mismatch("boolean", &other),
        }
    }
}

impl Encode for f64 {
    fn encode(&self) -> Value {
        Value::Real(*self)
    }
}

impl Encode for f32 {
    fn encode(&self) -> Value {
        Value::Real(f64::from(*self))
    }
}

impl Decode for f64 {
    fn decode(value: Value) -> Result<Self> {
        match value {
            Value::Real(f) => Ok(f),
            Value::Integer(i) => Ok(i as f64),
            other => mismatch("real", &other),
        }
    }
}

impl Decode for f32 {
    fn decode(value: Value) -> Result<Self> {
        f64::decode(value).map(|f| f as f32)
    }
}

impl Encode for str {
    fn encode(&self) -> Value {
        Value::Text(self.to_string())
    }
}

impl Encode for String {
    fn encode(&self) -> Value {
        Value::Text(self.clone())
    }
}

impl Decode for String {
    fn decode(value: Value) -> Result<Self> {
        match value {
            Value::Text(s) => Ok(s),
            other => mismatch("text", &other),
        }
    }
}

impl Encode for [u8] {
    fn encode(&self) -> Value {
        Value::Blob(self.to_vec())
    }
}

impl Encode for Vec<u8> {
    fn encode(&self) -> Value {
        Value::Blob(self.clone())
    }
}

impl Decode for Vec<u8> {
    fn decode(value: Value) -> Result<Self> {
        match value {
            Value::Blob(b) => Ok(b),
            Value::Text(s) => Ok(s.into_bytes()),
            other => mismatch("blob", &other),
        }
    }
}

impl<T: Encode + ?Sized> Encode for &T {
    fn encode(&self) -> Value {
        (**self).encode()
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self) -> Value {
        self.as_ref().map_or(Value::Null, Encode::encode)
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::decode(other).map(Some),
        }
    }
}

impl<B> Encode for Cow<'_, B>
where
    B: Encode + ToOwned + ?Sized,
{
    fn encode(&self) -> Value {
        self.as_ref().encode()
    }
}

/// JSON column stored as text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Json<T>(pub T);

impl<T> Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> std::ops::DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Serialize> Encode for Json<T> {
    fn encode(&self) -> Value {
        Value::Text(serde_json::to_string(&self.0).unwrap_or_default())
    }
}

impl<T: DeserializeOwned> Decode for Json<T> {
    fn decode(value: Value) -> Result<Self> {
        let parsed = match &value {
            Value::Text(s) => serde_json::from_str(s),
            Value::Blob(b) => serde_json::from_slice(b),
            other => return mismatch("json text", other),
        };

        parsed
            .map(Json)
            .map_err(|e| Error::Decode(e.to_string()))
    }
}

/// A result row.
#[derive(Clone, Debug)]
pub struct SqliteRow {
    pub(crate) columns: Columns,
    pub(crate) values: Vec<Value>,
}

impl SqliteRow {
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }
}

pub trait ColumnIndex {
    fn index(&self, row: &SqliteRow) -> Result<usize>;
}

impl ColumnIndex for usize {
    fn index(&self, row: &SqliteRow) -> Result<usize> {
        if *self < row.values.len() {
            Ok(*self)
        } else {
            Err(Error::ColumnNotFound(self.to_string()))
        }
    }
}

impl ColumnIndex for &str {
    fn index(&self, row: &SqliteRow) -> Result<usize> {
        row.columns
            .iter()
            .position(|name| name.eq_ignore_ascii_case(self))
            .ok_or_else(|| Error::ColumnNotFound((*self).to_string()))
    }
}

pub trait Row {
    fn try_get<T: Decode, I: ColumnIndex>(&self, index: I) -> Result<T>;

    fn get<T: Decode, I: ColumnIndex>(&self, index: I) -> T {
        match self.try_get(index) {
            Ok(value) => value,
            Err(err) => panic!("failed to read column: {err}"),
        }
    }
}

impl Row for SqliteRow {
    fn try_get<T: Decode, I: ColumnIndex>(&self, index: I) -> Result<T> {
        let idx = index.index(self)?;
        T::decode(self.values[idx].clone())
    }
}

/// Build a type from a row.
pub trait FromRow<'r, R>: Sized {
    fn from_row(row: &'r R) -> Result<Self>;
}

macro_rules! tuple_from_row {
    ($(($($T:ident $i:tt),+)),*) => {$(
        impl<'r, $($T: Decode),+> FromRow<'r, SqliteRow> for ($($T,)+) {
            fn from_row(row: &'r SqliteRow) -> Result<Self> {
                Ok(($(row.try_get::<$T, usize>($i)?,)+))
            }
        }
    )*};
}

tuple_from_row!(
    (A 0),
    (A 0, B 1),
    (A 0, B 1, C 2),
    (A 0, B 1, C 2, D 3),
    (A 0, B 1, C 2, D 3, E 4),
    (A 0, B 1, C 2, D 3, E 4, F 5),
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6),
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
);
