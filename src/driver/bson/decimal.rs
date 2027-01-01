//! IEEE 754-2008 Decimal128 with a binary significand, printed as MongoDB prints it: every digit and the exponent are
//! kept, `1.20` stays `1.20` and `1E+3` does not become `1000`.

/// The largest coefficient of 34 digits, what is over it counts as zero
const MAX_COEFFICIENT: u128 = 10u128.pow(34) - 1;
const BIAS: i32 = 6176;

pub fn to_string(bytes: [u8; 16]) -> String {
    let bits = u128::from_le_bytes(bytes);
    let negative = bits >> 127 != 0;
    let sign = if negative { "-" } else { "" };
    let combination = (bits >> 122) & 0x1f;
    match combination {
        // MongoDB prints one NaN, whatever its sign and payload
        0x1f => return "NaN".to_string(),
        0x1e => return format!("{sign}Infinity"),
        _ => {}
    }
    // With the two bits after the sign set the exponent sits lower and the coefficient is over 34 digits: a zero
    let (biased, coefficient) = if combination >> 3 == 3 {
        (bits >> 111, 0)
    } else {
        (bits >> 113, bits & ((1 << 113) - 1))
    };
    let coefficient = if coefficient > MAX_COEFFICIENT { 0 } else { coefficient };
    let exponent = (biased & 0x3fff) as i32 - BIAS;

    let digits = coefficient.to_string();
    // The exponent of the first digit
    let adjusted = exponent + digits.len() as i32 - 1;
    if exponent > 0 || adjusted < -6 {
        let (first, rest) = digits.split_at(1);
        let point = if rest.is_empty() { "" } else { "." };
        format!("{sign}{first}{point}{rest}E{adjusted:+}")
    } else if exponent == 0 {
        format!("{sign}{digits}")
    } else {
        let before = digits.len() as i32 + exponent;
        if before > 0 {
            let (whole, fraction) = digits.split_at(before as usize);
            format!("{sign}{whole}.{fraction}")
        } else {
            format!("{sign}0.{}{digits}", "0".repeat(before.unsigned_abs() as usize))
        }
    }
}
