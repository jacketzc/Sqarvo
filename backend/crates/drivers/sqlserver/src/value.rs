//! SQL Server `DECIMAL`、`NUMERIC` 和定点货币的无损 SPI 映射。

use sqarvo_common::{Error, Result};
use sqarvo_driver_api::{Decimal, Value};

const MAX_DECIMAL_COEFFICIENT: u128 = 10_u128.pow(38) - 1;

/// 用原生整数系数及小数位数转换 `DECIMAL` / `NUMERIC`。`None` 表示 SQL NULL。
pub fn decimal_value(coefficient: Option<i128>, scale: u8) -> Result<Value> {
    let Some(coefficient) = coefficient else {
        return Ok(Value::Null);
    };
    if scale > 38 || coefficient.unsigned_abs() > MAX_DECIMAL_COEFFICIENT {
        return Err(Error::internal(
            "SQL Server decimal exceeds 38 digits of precision or scale",
        ));
    }
    Decimal::new(coefficient.to_string(), i32::from(scale))
        .map(Value::Decimal)
        .map_err(Error::internal)
}

/// SQL Server 货币以万分之一为单位解码为整数后再转换。`SMALLMONEY` 的系数可无损扩展为 `i64`。
pub fn money_value(units: Option<i64>) -> Result<Value> {
    decimal_value(units.map(i128::from), 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_keeps_all_38_digits_and_scale() {
        assert_eq!(
            decimal_value(Some(99_999_999_999_999_999_999_999_999_999_999_999_999), 38).unwrap(),
            Value::Decimal(Decimal::new("99999999999999999999999999999999999999", 38).unwrap()),
        );
        assert_eq!(decimal_value(None, 38).unwrap(), Value::Null);
    }

    #[test]
    fn rejects_unrepresentable_native_decimal() {
        for (coefficient, scale) in [(i128::MIN, 0), (i128::MAX, 0), (1, 39)] {
            assert!(decimal_value(Some(coefficient), scale).is_err());
        }
    }

    #[test]
    fn money_preserves_both_endpoints_without_rounding() {
        for (units, exact) in [
            (i64::MIN, "-922337203685477.5808"),
            (i64::MAX, "922337203685477.5807"),
        ] {
            let Value::Decimal(decimal) = money_value(Some(units)).unwrap() else {
                panic!("expected a decimal for MONEY");
            };
            assert_eq!(decimal.to_string(), exact);
        }
        assert_eq!(money_value(None).unwrap(), Value::Null);
    }
}
