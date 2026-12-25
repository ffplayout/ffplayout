use sqlx::{
    Any, Decode, Type,
    any::{AnyTypeInfo, AnyValueRef},
};

/// Boolean settings are stored as integers in both database schemas.
pub(crate) struct DbBool(bool);

impl Type<Any> for DbBool {
    fn type_info() -> AnyTypeInfo {
        <i64 as Type<Any>>::type_info()
    }

    fn compatible(info: &AnyTypeInfo) -> bool {
        <i64 as Type<Any>>::compatible(info) || <bool as Type<Any>>::compatible(info)
    }
}

impl Decode<'_, Any> for DbBool {
    fn decode(value: AnyValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        use sqlx::ValueRef;

        if <bool as Type<Any>>::compatible(&value.type_info()) {
            return Ok(Self(<bool as Decode<Any>>::decode(value)?));
        }

        Ok(Self(<i64 as Decode<Any>>::decode(value)? != 0))
    }
}

impl From<DbBool> for bool {
    fn from(value: DbBool) -> Self {
        value.0
    }
}

/// Match SQLite REAL and PostgreSQL double precision while retaining the
/// public f32 preset fields.
pub(crate) struct DbFloat(f64);

impl Type<Any> for DbFloat {
    fn type_info() -> AnyTypeInfo {
        <f64 as Type<Any>>::type_info()
    }

    fn compatible(info: &AnyTypeInfo) -> bool {
        <f64 as Type<Any>>::compatible(info)
    }
}

impl Decode<'_, Any> for DbFloat {
    fn decode(value: AnyValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self(<f64 as Decode<Any>>::decode(value)?))
    }
}

impl From<DbFloat> for f32 {
    fn from(value: DbFloat) -> Self {
        value.0 as f32
    }
}
