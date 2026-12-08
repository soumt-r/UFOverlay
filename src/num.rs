//! Number → text without Rust's float formatter. `format!("{:.2}", x)` and
//! `{}` on a float pull in about 20 KB of exact decimal conversion (Grisu /
//! Dragon); every number UFOverlay shows or saves has a known, small number
//! of decimals, so integer arithmetic does the job.

/// `v` with exactly `d` decimals: `fixed(1.5, 2)` = "1.50".
pub fn fixed(v: f32, d: u32) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    let p = 10i64.pow(d);
    let n = (v as f64 * p as f64).round_ties_even() as i64;
    let mut s = String::new();
    if n < 0 {
        s.push('-');
    }
    let a = n.unsigned_abs();
    s += &(a / p as u64).to_string();
    if d > 0 {
        let frac = (a % p as u64).to_string();
        s.push('.');
        for _ in frac.len()..d as usize {
            s.push('0');
        }
        s += &frac;
    }
    s
}

/// At most `d` decimals, trailing zeros dropped: `trim(1.50, 4)` = "1.5",
/// `trim(2.0, 4)` = "2".
pub fn trim(v: f32, d: u32) -> String {
    let s = fixed(v, d);
    if !s.contains('.') {
        return s;
    }
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// `f32::clamp` without its panic message, which formats both bounds and so
/// links the float formatter. A NaN input comes out as `lo`.
pub trait Clampf {
    fn clampf(self, lo: f32, hi: f32) -> f32;
}

impl Clampf for f32 {
    #[inline]
    fn clampf(self, lo: f32, hi: f32) -> f32 {
        self.max(lo).min(hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_std_formatting() {
        // Everything UFOverlay prints, against the std formatter. Exact ties
        // (0.5, 2.75 at one decimal) round to even, as std does.
        let samples = [
            0.0f32, 1.0, -1.0, 0.5, 1.5, 0.085, 0.3, 0.7, 2.75, 12.0, 0.04, -0.33441, 0.94053, 1.32106, 15.0, 144.0, 0.0001, -2.5, 3.14158,
            1234.5678, -0.00004,
        ];
        for &v in &samples {
            for d in 0..=5u32 {
                let ours = fixed(v, d);
                let std = format!("{v:.*}", d as usize);
                // std prints "-0.00" for tiny negatives; we print "0.00" (better in files).
                let std = if std.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') {
                    std.trim_start_matches('-').to_string()
                } else {
                    std
                };
                assert_eq!(ours, std, "fixed({v}, {d})");
            }
            assert_eq!(trim(v, 5).parse::<f32>().unwrap(), format!("{v:.5}").parse::<f32>().unwrap(), "trim({v})");
        }
        assert_eq!(trim(1.5, 4), "1.5");
        assert_eq!(trim(2.0, 4), "2");
        assert_eq!(trim(0.085, 4), "0.085");
        assert_eq!(trim(-0.00001, 4), "0");
        assert_eq!(fixed(f32::NAN, 2), "0");
    }
}
