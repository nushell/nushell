//! A Range is an iterator over integers or floats.

use crate::{ShellError, Signals, Span, Value, ast::RangeInclusion};
use core::ops::Bound;
use serde::{Deserialize, Serialize};
use std::{cmp::Ordering, fmt::Display, str::FromStr};
use winnow::Parser;

mod int_range {
    use crate::{FromValue, ShellError, Signals, Span, Value, ast::RangeInclusion};
    use serde::{Deserialize, Serialize};
    use std::{
        cmp::Ordering,
        fmt::Display,
        hash::{Hash, Hasher},
        ops::Bound,
    };

    use super::Range;

    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    pub struct IntRange {
        pub(crate) start: i64,
        pub(crate) step: i64,
        pub(crate) end: Bound<i64>,
    }

    impl IntRange {
        pub fn new(
            start: Value,
            next: Value,
            end: Value,
            inclusion: RangeInclusion,
            span: Span,
        ) -> Result<Self, ShellError> {
            fn to_int(value: Value) -> Result<Option<i64>, ShellError> {
                match value {
                    Value::Int { val, .. } => Ok(Some(val)),
                    Value::Nothing { .. } => Ok(None),
                    val => Err(ShellError::CantConvert {
                        to_type: "int".into(),
                        from_type: val.get_type().to_string(),
                        span: val.span(),
                        help: None,
                    }),
                }
            }

            let start = to_int(start)?.unwrap_or(0);

            let next_span = next.span();
            let next = to_int(next)?;
            if next.is_some_and(|next| next == start) {
                return Err(ShellError::CannotCreateRange { span: next_span });
            }

            let end = to_int(end)?;

            let step = match (next, end) {
                (Some(next), Some(end)) => {
                    if (next < start) != (end < start) {
                        None
                    } else {
                        next.checked_sub(start)
                    }
                }
                (Some(next), None) => next.checked_sub(start),
                (None, Some(end)) => Some(if end < start { -1 } else { 1 }),
                (None, None) => Some(1),
            }
            .ok_or(ShellError::CannotCreateRange { span })?;

            let end = if let Some(end) = end {
                match inclusion {
                    RangeInclusion::Inclusive => Bound::Included(end),
                    RangeInclusion::RightExclusive => Bound::Excluded(end),
                }
            } else {
                Bound::Unbounded
            };

            Ok(Self { start, step, end })
        }

        pub fn start(&self) -> i64 {
            self.start
        }

        // Resolves the absolute start position given the length of the input value
        pub fn absolute_start(&self, len: u64) -> u64 {
            match self.start {
                start if start < 0 => len.saturating_sub(start.unsigned_abs()),
                start => len.min(start.unsigned_abs()),
            }
        }

        /// Returns the distance between the start and end of the range
        /// The result will always be 0 or positive
        pub fn distance(&self) -> Bound<u64> {
            match self.end {
                Bound::Unbounded => Bound::Unbounded,
                Bound::Included(end) | Bound::Excluded(end) if self.start > end => {
                    Bound::Excluded(0)
                }
                Bound::Included(end) => Bound::Included(end.abs_diff(self.start)),
                Bound::Excluded(end) => Bound::Excluded(end.abs_diff(self.start)),
            }
        }

        pub fn end(&self) -> Bound<i64> {
            self.end
        }

        pub fn absolute_end(&self, len: u64) -> Bound<u64> {
            match self.end {
                Bound::Unbounded => Bound::Unbounded,
                Bound::Included(i) => match i {
                    _ if len == 0 => Bound::Excluded(0),
                    i if i < 0 => Bound::Excluded(len.saturating_sub((i + 1).unsigned_abs())),
                    i => Bound::Included((len.saturating_sub(1)).min(i.unsigned_abs())),
                },
                Bound::Excluded(i) => Bound::Excluded(match i {
                    i if i < 0 => len.saturating_sub(i.unsigned_abs()),
                    i => len.min(i.unsigned_abs()),
                }),
            }
        }

        pub fn absolute_bounds(&self, len: usize) -> (usize, Bound<usize>) {
            let start = self.absolute_start(len as u64) as usize;
            let end = self.absolute_end(len as u64).map(|e| e as usize);
            match end {
                Bound::Excluded(end) | Bound::Included(end) if end < start => {
                    (start, Bound::Excluded(start))
                }
                Bound::Excluded(end) => (start, Bound::Excluded(end)),
                Bound::Included(end) => (start, Bound::Included(end)),
                Bound::Unbounded => (start, Bound::Unbounded),
            }
        }

        pub fn step(&self) -> i64 {
            self.step
        }

        pub fn is_unbounded(&self) -> bool {
            self.end == Bound::Unbounded
        }

        pub fn is_relative(&self) -> bool {
            self.is_start_relative() || self.is_end_relative()
        }

        pub fn is_start_relative(&self) -> bool {
            self.start < 0
        }

        pub fn is_end_relative(&self) -> bool {
            match self.end {
                Bound::Included(end) | Bound::Excluded(end) => end < 0,
                _ => false,
            }
        }

        pub fn contains(&self, value: i64) -> bool {
            if self.step < 0 {
                // Decreasing range
                if value > self.start {
                    return false;
                }
                match self.end {
                    Bound::Included(end) if value < end => return false,
                    Bound::Excluded(end) if value <= end => return false,
                    _ => {}
                };
            } else {
                // Increasing range
                if value < self.start {
                    return false;
                }
                match self.end {
                    Bound::Included(end) if value > end => return false,
                    Bound::Excluded(end) if value >= end => return false,
                    _ => {}
                };
            }
            value
                .abs_diff(self.start)
                .is_multiple_of(self.step.unsigned_abs())
        }

        pub fn into_range_iter(self, signals: Signals) -> Iter {
            Iter {
                current: Some(self.start),
                step: self.step,
                end: self.end,
                signals,
            }
        }
    }

    impl Ord for IntRange {
        fn cmp(&self, other: &Self) -> Ordering {
            // Ranges are compared roughly according to their list representation.
            // Compare in order:
            // - the head element (start)
            // - the tail elements (step)
            // - the length (end)
            self.start
                .cmp(&other.start)
                .then(self.step.cmp(&other.step))
                .then_with(|| match (self.end, other.end) {
                    (Bound::Included(l), Bound::Included(r))
                    | (Bound::Excluded(l), Bound::Excluded(r)) => {
                        let ord = l.cmp(&r);
                        if self.step < 0 { ord.reverse() } else { ord }
                    }
                    (Bound::Included(l), Bound::Excluded(r)) => match l.cmp(&r) {
                        Ordering::Equal => Ordering::Greater,
                        ord if self.step < 0 => ord.reverse(),
                        ord => ord,
                    },
                    (Bound::Excluded(l), Bound::Included(r)) => match l.cmp(&r) {
                        Ordering::Equal => Ordering::Less,
                        ord if self.step < 0 => ord.reverse(),
                        ord => ord,
                    },
                    (Bound::Included(_), Bound::Unbounded) => Ordering::Less,
                    (Bound::Excluded(_), Bound::Unbounded) => Ordering::Less,
                    (Bound::Unbounded, Bound::Included(_)) => Ordering::Greater,
                    (Bound::Unbounded, Bound::Excluded(_)) => Ordering::Greater,
                    (Bound::Unbounded, Bound::Unbounded) => Ordering::Equal,
                })
        }
    }

    impl PartialOrd for IntRange {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl PartialEq for IntRange {
        fn eq(&self, other: &Self) -> bool {
            self.start == other.start && self.step == other.step && self.end == other.end
        }
    }

    impl Eq for IntRange {}

    impl Hash for IntRange {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.start.hash(state);
            self.step.hash(state);
            self.end.hash(state);
        }
    }

    impl Display for IntRange {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}..", self.start)?;
            if self.step != 1 {
                write!(f, "{}..", self.start + self.step)?;
            }
            match self.end {
                Bound::Included(end) => write!(f, "{end}"),
                Bound::Excluded(end) => write!(f, "<{end}"),
                Bound::Unbounded => Ok(()),
            }
        }
    }

    impl FromValue for IntRange {
        fn from_value(v: Value) -> Result<Self, ShellError> {
            let span = v.span();
            let range = Range::from_value(v)?;
            match range {
                Range::IntRange(v) => Ok(v),
                Range::FloatRange(_) => Err(ShellError::TypeMismatch {
                    err_message: "expected an int range".into(),
                    span,
                }),
            }
        }
    }

    pub struct Iter {
        current: Option<i64>,
        step: i64,
        end: Bound<i64>,
        signals: Signals,
    }

    impl Iterator for Iter {
        type Item = i64;

        fn next(&mut self) -> Option<Self::Item> {
            if let Some(current) = self.current {
                let not_end = match (self.step < 0, self.end) {
                    (true, Bound::Included(end)) => current >= end,
                    (true, Bound::Excluded(end)) => current > end,
                    (false, Bound::Included(end)) => current <= end,
                    (false, Bound::Excluded(end)) => current < end,
                    (_, Bound::Unbounded) => true, // will stop once integer overflows
                };

                if not_end && !self.signals.interrupted() {
                    self.current = current.checked_add(self.step);
                    Some(current)
                } else {
                    self.current = None;
                    None
                }
            } else {
                None
            }
        }
    }
}

mod float_range {
    use crate::{IntRange, Range, ShellError, Signals, Span, Value, ast::RangeInclusion, hash_f64};
    use nu_utils::ObviousFloat;
    use serde::{Deserialize, Serialize};
    use std::{
        cmp::Ordering,
        fmt::Display,
        hash::{Hash, Hasher},
        ops::Bound,
    };

    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    pub struct FloatRange {
        pub(crate) start: f64,
        pub(crate) step: f64,
        pub(crate) end: Bound<f64>,
    }

    impl FloatRange {
        pub fn new(
            start: Value,
            next: Value,
            end: Value,
            inclusion: RangeInclusion,
            span: Span,
        ) -> Result<Self, ShellError> {
            fn to_float(value: Value) -> Result<Option<f64>, ShellError> {
                match value {
                    Value::Float { val, .. } => Ok(Some(val)),
                    Value::Int { val, .. } => Ok(Some(val as f64)),
                    Value::Nothing { .. } => Ok(None),
                    val => Err(ShellError::CantConvert {
                        to_type: "float".into(),
                        from_type: val.get_type().to_string(),
                        span: val.span(),
                        help: None,
                    }),
                }
            }

            // `start` must be finite (not NaN or infinity).
            // `next` must be finite and not equal to `start`.
            // `end` must not be NaN (but can be infinite).
            //
            // TODO: better error messages for the restrictions above

            let start_span = start.span();
            let start = to_float(start)?.unwrap_or(0.0);
            if !start.is_finite() {
                return Err(ShellError::CannotCreateRange { span: start_span });
            }

            let end_span = end.span();
            let end = to_float(end)?;
            if end.is_some_and(f64::is_nan) {
                return Err(ShellError::CannotCreateRange { span: end_span });
            }

            let next_span = next.span();
            let next = to_float(next)?;
            if next.is_some_and(|next| next == start || !next.is_finite()) {
                return Err(ShellError::CannotCreateRange { span: next_span });
            }

            let step = match (next, end) {
                (Some(next), Some(end)) => {
                    if (next < start) != (end < start) {
                        return Err(ShellError::CannotCreateRange { span });
                    }
                    next - start
                }
                (Some(next), None) => next - start,
                (None, Some(end)) => {
                    let diff = end - start;
                    if diff == 0.0 {
                        return Err(ShellError::CannotCreateRange { span });
                    }
                    if diff.abs() < 1.0 {
                        // For float ranges with small differences, compute a natural
                        // step based on the order of magnitude of the difference,
                        // so that `0.1..0.3` yields 0.1, 0.2, 0.3.
                        let magnitude = 10.0_f64.powf(diff.abs().log10().floor());
                        diff.signum() * magnitude
                    } else if diff > 0.0 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                (None, None) => 1.0,
            };

            let end = if let Some(end) = end {
                if end.is_infinite() {
                    Bound::Unbounded
                } else {
                    match inclusion {
                        RangeInclusion::Inclusive => Bound::Included(end),
                        RangeInclusion::RightExclusive => Bound::Excluded(end),
                    }
                }
            } else {
                Bound::Unbounded
            };

            Ok(Self { start, step, end })
        }

        pub fn start(&self) -> f64 {
            self.start
        }

        pub fn end(&self) -> Bound<f64> {
            self.end
        }

        pub fn step(&self) -> f64 {
            self.step
        }

        pub fn is_unbounded(&self) -> bool {
            self.end == Bound::Unbounded
        }

        pub fn contains(&self, value: f64) -> bool {
            if self.step < 0.0 {
                // Decreasing range
                if value > self.start {
                    return false;
                }
                match self.end {
                    Bound::Included(end) if value < end => return false,
                    Bound::Excluded(end) if value <= end => return false,
                    _ => {}
                };
            } else {
                // Increasing range
                if value < self.start {
                    return false;
                }
                match self.end {
                    Bound::Included(end) if value > end => return false,
                    Bound::Excluded(end) if value >= end => return false,
                    _ => {}
                };
            }
            ((value - self.start) % self.step).abs() < f64::EPSILON
        }

        pub fn into_range_iter(self, signals: Signals) -> Iter {
            // Choose a decimal scale from `start` and `next` so fractional steps
            // preserve exact decimals while cleaning up floating-point artifacts
            // like 0.30000000000000004.
            let round_factor = if self.step.abs() >= 1.0 || self.step == 0.0 {
                0.0 // sentinel: no rounding
            } else {
                scale_for_range(self.start, self.step)
            };
            Iter {
                start: self.start,
                step: self.step,
                end: self.end,
                iter: Some(0),
                round_factor,
                signals,
            }
        }
    }

    // At 2^52 and above every finite f64 is already an integer (no fractional bits left).
    const MAX_FRACTIONAL_FLOAT: f64 = 4_503_599_627_370_496.0; // 2^52
    // 11 significant digits, counted on the larger endpoint: keeps intentional high-precision
    // literals intact in the tight pass, while sending 12-15-digit accumulation artifacts (e.g.
    // repeated `+ 0.1`) to the loose pass.
    const CLEAN_DECIMAL_LIMIT: f64 = 100_000_000_000.0; // 10^11
    // A 12th digit counts only when both endpoints need it, as when both are typed with the same
    // tail (`8.40000000001..8.41000000001`). A lone one is as likely to be noise that lands within
    // 4 ULPs of the grid by chance: `712.4604 - 712.3829` gives 0.0775000000001.
    const PAIRED_DECIMAL_LIMIT: f64 = 1_000_000_000_000.0; // 10^12
    // The loose pass accepts a value within this fraction of a grid cell (`1 / factor`) and of the
    // step, so a snap moves `start` or `next` by at most 2e-4 of the step, or a few ULPs of the
    // larger endpoint where that is more. A value well off every grid, like 1/3 or 1/7, never
    // snaps; one close to a grid, like 1/9999, does. The fraction covers subtracting operands with
    // 12 significant digits: one ULP of `62304802710.2` is 7.6e-6, 7.6e-5 of a 1-decimal cell, and
    // one ULP below 2^20 (about 1e6) is 1.2e-10, 1.2e-4 of a 6-decimal cell.
    const LOOSE_CELL_FRACTION: f64 = 2e-4;
    // 10^22 is the largest power of ten an f64 holds exactly, so `powi` and the rounding stay exact
    // up to 22 places. Steps down to about 1e-17 still find their decimal.
    const MAX_DECIMAL_PLACES: i32 = 22;

    /// The rounding factor for a range from `start` by `step`, 0.0 for none.
    ///
    /// `start` and `next` each take their decimal places from the tight pass, a clean decimal of at
    /// most 11 significant digits (12 when both need them), or failing that from the loose pass,
    /// which allows the drift of a subtraction or a long sum (e.g. `(100.1 - 99.9)..0.3..5.0`). The
    /// factor covers the finer of the two. It is 0.0 when either fits no grid, or when the step
    /// disappears on the grid and every value would round back to `start`.
    fn scale_for_range(start: f64, step: f64) -> f64 {
        let next = start + step;
        let magnitude = start.abs().max(next.abs());
        let tight = |x: f64, limit: f64| decimal_places(x, magnitude, 0.0, limit);
        let loose_tol = LOOSE_CELL_FRACTION * step.abs();
        let loose = |x: f64| decimal_places(x, magnitude, loose_tol, MAX_FRACTIONAL_FLOAT);
        let (a, b) = match (
            tight(start, CLEAN_DECIMAL_LIMIT),
            tight(next, CLEAN_DECIMAL_LIMIT),
        ) {
            (None, None) => match (
                tight(start, PAIRED_DECIMAL_LIMIT),
                tight(next, PAIRED_DECIMAL_LIMIT),
            ) {
                (Some(a), Some(b)) => (Some(a), Some(b)),
                _ => (loose(start), loose(next)),
            },
            (a, b) => (a.or_else(|| loose(start)), b.or_else(|| loose(next))),
        };
        let (Some(a), Some(b)) = (a, b) else {
            return 0.0;
        };
        let factor = 10.0_f64.powi(a.max(b));
        // A step lost in the tolerance would round every value back to `start`.
        if (next * factor).round() == (start * factor).round() {
            0.0
        } else {
            factor
        }
    }

    /// The decimal places, at most `MAX_DECIMAL_PLACES`, whose grid `x` fits best: the smallest
    /// distance to the grid as a fraction of the grid's cell (`1 / factor`), fewest places on a tie.
    /// `x` fits a grid within a few ULPs of `magnitude`, the larger of `start` and `next`, while that
    /// is under 1% of the cell, or within `loose_tol` capped at `LOOSE_CELL_FRACTION` of the cell.
    /// The factor rounds both endpoints, so `magnitude * factor` stays below `max_scaled`, and below
    /// `PAIRED_DECIMAL_LIMIT` past 15 places.
    ///
    /// Taking the best fit rather than the fewest places keeps `100.30010001 - 100.0` at 8 places
    /// when the loose tolerance would also accept `0.3001` (1e-4 of a 4-place cell, ~1e-6 at 8).
    fn decimal_places(x: f64, magnitude: f64, loose_tol: f64, max_scaled: f64) -> Option<i32> {
        // A few ULPs, so a start or next built by a short sum still finds its decimal.
        let tight_tol = 4.0 * f64::EPSILON * magnitude;
        (0..=MAX_DECIMAL_PLACES)
            .filter_map(|places| {
                let factor = 10.0_f64.powi(places);
                // Past 15 places both passes stop at 12 significant digits, as the tight pass
                // already does, so only values below 1e-4 reach them. The loose pass's 2^52 limit
                // would let a 16-digit value like 0.1285714285714286 (0.1 + 0.2 / 7) fit its own
                // exact form there and round every value of its range at that digit.
                let max_scaled = if places > 15 {
                    max_scaled.min(PAIRED_DECIMAL_LIMIT)
                } else {
                    max_scaled
                };
                if magnitude * factor >= max_scaled {
                    return None;
                }
                // Keep tolerances small relative to 1/factor, so a coarse ULP at large magnitudes
                // or a repeating fraction cannot snap onto a decimal grid.
                let mut tol = loose_tol.min(LOOSE_CELL_FRACTION / factor);
                if tight_tol * factor < 0.01 {
                    tol = tol.max(tight_tol);
                }
                let distance = ((x * factor).round() / factor - x).abs();
                // Every f64 lies exactly on the grid of its own 15-17 digit form, so no fit counts
                // as closer than the few-ULP `tight_tol`. With only `tight_tol` (the tight pass)
                // the fit then grows with `places`, and the fewest places that fit win.
                (distance <= tol).then_some((places, distance.max(tight_tol) * factor))
            })
            // `min_by` returns the first of equal elements, so a tie keeps the fewest places.
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(places, _)| places)
    }

    impl Ord for FloatRange {
        fn cmp(&self, other: &Self) -> Ordering {
            fn float_cmp(a: f64, b: f64) -> Ordering {
                // There is no way a `FloatRange` can have NaN values:
                // - `FloatRange::new` ensures no values are NaN.
                // - `From<IntRange> for FloatRange` cannot give NaNs either.
                // - There are no other ways to create a `FloatRange`.
                // - There is no way to modify values of a `FloatRange`.
                a.partial_cmp(&b).expect("not NaN")
            }

            // Ranges are compared roughly according to their list representation.
            // Compare in order:
            // - the head element (start)
            // - the tail elements (step)
            // - the length (end)
            float_cmp(self.start, other.start)
                .then(float_cmp(self.step, other.step))
                .then_with(|| match (self.end, other.end) {
                    (Bound::Included(l), Bound::Included(r))
                    | (Bound::Excluded(l), Bound::Excluded(r)) => {
                        let ord = float_cmp(l, r);
                        if self.step < 0.0 { ord.reverse() } else { ord }
                    }
                    (Bound::Included(l), Bound::Excluded(r)) => match float_cmp(l, r) {
                        Ordering::Equal => Ordering::Greater,
                        ord if self.step < 0.0 => ord.reverse(),
                        ord => ord,
                    },
                    (Bound::Excluded(l), Bound::Included(r)) => match float_cmp(l, r) {
                        Ordering::Equal => Ordering::Less,
                        ord if self.step < 0.0 => ord.reverse(),
                        ord => ord,
                    },
                    (Bound::Included(_), Bound::Unbounded) => Ordering::Less,
                    (Bound::Excluded(_), Bound::Unbounded) => Ordering::Less,
                    (Bound::Unbounded, Bound::Included(_)) => Ordering::Greater,
                    (Bound::Unbounded, Bound::Excluded(_)) => Ordering::Greater,
                    (Bound::Unbounded, Bound::Unbounded) => Ordering::Equal,
                })
        }
    }

    impl PartialOrd for FloatRange {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl PartialEq for FloatRange {
        fn eq(&self, other: &Self) -> bool {
            self.start == other.start && self.step == other.step && self.end == other.end
        }
    }

    impl Eq for FloatRange {}

    impl Hash for FloatRange {
        /// Consistent with [`PartialEq`], which compares the fields with `f64 ==`.
        fn hash<H: Hasher>(&self, state: &mut H) {
            hash_f64(self.start, state);
            hash_f64(self.step, state);
            std::mem::discriminant(&self.end).hash(state);
            if let Bound::Included(v) | Bound::Excluded(v) = self.end {
                hash_f64(v, state);
            }
        }
    }

    impl Display for FloatRange {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}..", ObviousFloat(self.start))?;
            if self.step != 1f64 {
                write!(f, "{}..", ObviousFloat(self.start + self.step))?;
            }
            match self.end {
                Bound::Included(end) => write!(f, "{}", ObviousFloat(end)),
                Bound::Excluded(end) => write!(f, "<{}", ObviousFloat(end)),
                Bound::Unbounded => Ok(()),
            }
        }
    }

    impl From<IntRange> for FloatRange {
        fn from(range: IntRange) -> Self {
            Self {
                start: range.start as f64,
                step: range.step as f64,
                end: match range.end {
                    Bound::Included(b) => Bound::Included(b as f64),
                    Bound::Excluded(b) => Bound::Excluded(b as f64),
                    Bound::Unbounded => Bound::Unbounded,
                },
            }
        }
    }

    impl From<Range> for FloatRange {
        fn from(range: Range) -> Self {
            match range {
                Range::IntRange(range) => range.into(),
                Range::FloatRange(range) => range,
            }
        }
    }

    pub struct Iter {
        start: f64,
        step: f64,
        end: Bound<f64>,
        iter: Option<u64>,
        round_factor: f64,
        signals: Signals,
    }

    impl Iterator for Iter {
        type Item = f64;

        fn next(&mut self) -> Option<Self::Item> {
            if let Some(iter) = self.iter {
                let current = self.start + self.step * iter as f64;

                // Snap only tiny floating-point drift (quotient very close to integer).
                let quotient = current / self.step;
                let value = if (quotient - quotient.round()).abs() < 1e-10 {
                    quotient.round() * self.step
                } else {
                    current
                };

                // At 2^52 and above the scaled value has no fraction left to round. `start` and
                // `next` scale below it, so only a very long range gets there.
                let value = if self.round_factor > 0.0
                    && (value * self.round_factor).abs() < MAX_FRACTIONAL_FLOAT
                {
                    (value * self.round_factor).round() / self.round_factor
                } else {
                    value
                };

                // Use an epsilon tolerance to handle floating-point precision
                // issues in the end-bound comparison.
                const EPS: f64 = f64::EPSILON * 100.0;
                let not_end = match (self.step < 0.0, self.end) {
                    (true, Bound::Included(end)) => value + EPS >= end,
                    (true, Bound::Excluded(end)) => value - EPS > end,
                    (false, Bound::Included(end)) => value <= end + EPS,
                    (false, Bound::Excluded(end)) => value < end - EPS,
                    (_, Bound::Unbounded) => value.is_finite(),
                };

                if not_end && !self.signals.interrupted() {
                    self.iter = iter.checked_add(1);
                    Some(value)
                } else {
                    self.iter = None;
                    None
                }
            } else {
                None
            }
        }
    }
}

pub use float_range::FloatRange;
pub use int_range::IntRange;

#[derive(Debug, Clone, Copy)]
pub enum Range {
    IntRange(IntRange),
    FloatRange(FloatRange),
}

impl Range {
    pub fn new(
        start: Value,
        next: Value,
        end: Value,
        inclusion: RangeInclusion,
        span: Span,
    ) -> Result<Self, ShellError> {
        // promote to float range if any Value is float
        if matches!(start, Value::Float { .. })
            || matches!(next, Value::Float { .. })
            || matches!(end, Value::Float { .. })
        {
            FloatRange::new(start, next, end, inclusion, span).map(Self::FloatRange)
        } else {
            IntRange::new(start, next, end, inclusion, span).map(Self::IntRange)
        }
    }

    pub fn new_int(
        start: impl Into<Option<i64>>,
        next: impl Into<Option<i64>>,
        end: impl Into<Option<Bound<i64>>>,
    ) -> Self {
        let start = start.into().unwrap_or(0);
        let end = end.into().unwrap_or(Bound::Unbounded);
        let step = next.into().map(|next| next - start).unwrap_or(match end {
            Bound::Unbounded => 1,
            Bound::Included(end) | Bound::Excluded(end) if start <= end => 1,
            _ => -1,
        });
        Range::IntRange(IntRange { start, step, end })
    }

    pub fn new_float(
        start: impl Into<Option<f64>>,
        next: impl Into<Option<f64>>,
        end: impl Into<Option<Bound<f64>>>,
    ) -> Self {
        let start = start.into().unwrap_or(0.0);
        let end = end.into().unwrap_or(Bound::Unbounded);
        let step = next.into().map(|next| next - start).unwrap_or(match end {
            Bound::Unbounded => 1.0,
            Bound::Included(end) | Bound::Excluded(end) if start <= end => 1.0,
            _ => -1.0,
        });
        Range::FloatRange(FloatRange { start, step, end })
    }

    pub fn contains(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::IntRange(range), Value::Int { val, .. }) => range.contains(*val),
            (Self::IntRange(range), Value::Float { val, .. }) => {
                FloatRange::from(*range).contains(*val)
            }
            (Self::FloatRange(range), Value::Int { val, .. }) => range.contains(*val as f64),
            (Self::FloatRange(range), Value::Float { val, .. }) => range.contains(*val),
            _ => false,
        }
    }

    pub fn is_bounded(&self) -> bool {
        match self {
            Range::IntRange(range) => range.end() != Bound::<i64>::Unbounded,
            Range::FloatRange(range) => range.end() != Bound::<f64>::Unbounded,
        }
    }

    pub fn into_range_iter(self, span: Span, signals: Signals) -> Iter {
        match self {
            Range::IntRange(range) => Iter::IntIter(range.into_range_iter(signals), span),
            Range::FloatRange(range) => Iter::FloatIter(range.into_range_iter(signals), span),
        }
    }

    /// Returns an estimate of the memory size used by this Range in bytes
    pub fn memory_size(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

impl Ord for Range {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Range::IntRange(l), Range::IntRange(r)) => l.cmp(r),
            (Range::FloatRange(l), Range::FloatRange(r)) => l.cmp(r),
            (Range::IntRange(int), Range::FloatRange(float)) => FloatRange::from(*int).cmp(float),
            (Range::FloatRange(float), Range::IntRange(int)) => float.cmp(&FloatRange::from(*int)),
        }
    }
}

impl PartialOrd for Range {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Range {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Range::IntRange(l), Range::IntRange(r)) => l == r,
            (Range::FloatRange(l), Range::FloatRange(r)) => l == r,
            (Range::IntRange(int), Range::FloatRange(float)) => FloatRange::from(*int) == *float,
            (Range::FloatRange(float), Range::IntRange(int)) => *float == FloatRange::from(*int),
        }
    }
}

impl Eq for Range {}

impl Display for Range {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Range::IntRange(range) => write!(f, "{range}"),
            Range::FloatRange(range) => write!(f, "{range}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not parse range {attempted:?}")]
pub struct ParseRangeError {
    attempted: String,
}

impl FromStr for Range {
    type Err = ParseRangeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse::range.parse(s).map_err(|_| ParseRangeError {
            attempted: s.to_owned(),
        })
    }
}

impl Serialize for Range {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.to_string().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Range {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Range::from_str(&s).map_err(serde::de::Error::custom)
    }
}

impl From<IntRange> for Range {
    fn from(range: IntRange) -> Self {
        Self::IntRange(range)
    }
}

impl From<FloatRange> for Range {
    fn from(range: FloatRange) -> Self {
        Self::FloatRange(range)
    }
}

pub enum Iter {
    IntIter(int_range::Iter, Span),
    FloatIter(float_range::Iter, Span),
}

impl Iterator for Iter {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Iter::IntIter(iter, span) => iter.next().map(|val| Value::int(val, *span)),
            Iter::FloatIter(iter, span) => iter.next().map(|val| Value::float(val, *span)),
        }
    }
}

mod parse {
    use super::*;
    use winnow::{
        Result,
        ascii::*,
        combinator::*,
        error::{StrContext, StrContextValue},
    };

    #[derive(Copy, Clone)]
    enum Number {
        Int(i64),
        Float(f64),
    }

    // only simple numbers for now
    fn number(input: &mut &str) -> Result<Number> {
        fn float(input: &mut &str) -> Result<f64> {
            (opt("-"), digit0, ".", digit1)
                .take()
                .parse_to()
                .parse_next(input)
        }

        alt((float.map(Number::Float), dec_int.map(Number::Int))).parse_next(input)
    }

    struct Components {
        start: Option<Number>,
        step: Option<Number>,
        end: Option<Number>,
        exclusive: bool,
    }

    fn components(input: &mut &str) -> Result<Components> {
        let start = opt(number).parse_next(input)?;
        "..".parse_next(input)?;
        if opt("<").parse_next(input)?.is_some() {
            let end = opt(number).parse_next(input)?;
            eof.parse_next(input)?;
            return Ok(Components {
                start,
                step: None,
                end,
                exclusive: true,
            });
        }

        if opt(eof).parse_next(input)?.is_some() {
            return Ok(Components {
                start,
                step: None,
                end: None,
                exclusive: false,
            });
        }

        let step_or_end = number.parse_next(input)?;
        if opt(eof).parse_next(input)?.is_some() {
            return Ok(Components {
                start,
                step: None,
                end: step_or_end.into(),
                exclusive: false,
            });
        }

        "..".parse_next(input)?;
        if opt("<").parse_next(input)?.is_some() {
            let end = opt(number).parse_next(input)?;
            eof.parse_next(input)?;
            return Ok(Components {
                start,
                step: step_or_end.into(),
                end,
                exclusive: true,
            });
        }

        let end = opt(number).parse_next(input)?;
        eof.parse_next(input)?;
        Ok(Components {
            start,
            step: step_or_end.into(),
            end,
            exclusive: false,
        })
    }

    pub fn range(input: &mut &str) -> Result<Range> {
        let components = components.parse_next(input)?;
        if components.start.is_none() && components.end.is_none() {
            fail.context(StrContext::Expected(StrContextValue::Description(
                "needs bound either at start or end",
            )))
            .parse_next(input)?;
        }

        let use_float = matches!(components.start, Some(Number::Float(_)))
            || matches!(components.step, Some(Number::Float(_)))
            || matches!(components.end, Some(Number::Float(_)));

        let span = Span::unknown();
        let value = |number| match number {
            Some(Number::Float(i)) => Value::float(i, span),
            Some(Number::Int(i)) => Value::int(i, span),
            None => Value::nothing(span),
        };

        let start = value(components.start);
        let step = value(components.step);
        let end = value(components.end);
        let inclusion = if components.exclusive {
            RangeInclusion::RightExclusive
        } else {
            RangeInclusion::Inclusive
        };

        if use_float {
            match FloatRange::new(start, step, end, inclusion, span) {
                Ok(i) => Ok(Range::FloatRange(i)),
                Err(_) => fail
                    .context(StrContext::Expected(StrContextValue::Description(
                        "valid range",
                    )))
                    .parse_next(input),
            }
        } else {
            match IntRange::new(start, step, end, inclusion, span) {
                Ok(i) => Ok(Range::IntRange(i)),
                Err(_) => fail
                    .context(StrContext::Expected(StrContextValue::Description(
                        "valid range",
                    )))
                    .parse_next(input),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Signals;

    fn collect_float_range(start: f64, step: f64, end: f64, inclusive: bool) -> Vec<f64> {
        let end = if inclusive {
            Bound::Included(end)
        } else {
            Bound::Excluded(end)
        };
        let range = FloatRange { start, step, end };
        range
            .into_range_iter(Signals::empty())
            .collect::<Vec<f64>>()
    }

    #[test]
    fn float_range_small_step_inclusive() {
        let result = collect_float_range(0.1, 0.1, 0.3, true);
        assert_eq!(result.len(), 3);
        assert!((result[0] - 0.1).abs() < 1e-15);
        assert!((result[1] - 0.2).abs() < 1e-15);
        assert!((result[2] - 0.3).abs() < 1e-15);
    }

    #[test]
    fn float_range_tiny_step_inclusive() {
        let result = collect_float_range(0.001, 0.001, 0.005, true);
        assert_eq!(result.len(), 5);
        assert!((result[0] - 0.001).abs() < 1e-15);
        assert!((result[1] - 0.002).abs() < 1e-15);
        assert!((result[2] - 0.003).abs() < 1e-15);
        assert!((result[3] - 0.004).abs() < 1e-15);
        assert!((result[4] - 0.005).abs() < 1e-15);
    }

    #[test]
    fn float_range_integer_step_noninteger_start() {
        let result = collect_float_range(1.8, 1.0, 3.8, true);
        assert_eq!(result.len(), 3);
        assert!((result[0] - 1.8).abs() < 1e-15);
        assert!((result[1] - 2.8).abs() < 1e-15);
        assert!((result[2] - 3.8).abs() < 1e-15);
    }

    #[test]
    fn float_range_decreasing() {
        let result = collect_float_range(0.3, -0.1, 0.1, true);
        assert_eq!(result.len(), 3);
        assert!((result[0] - 0.3).abs() < 1e-15);
        assert!((result[1] - 0.2).abs() < 1e-15);
        assert!((result[2] - 0.1).abs() < 1e-15);
    }

    #[test]
    fn float_range_explicit_step_clean_values() {
        let result = collect_float_range(0.1, 0.2, 0.3, false);
        assert_eq!(result.len(), 1);
        assert!((result[0] - 0.1).abs() < 1e-15);
    }

    #[test]
    fn float_range_rounds_last_value() {
        // 0.1 + 0.1*2 = 0.30000000000000004 without rounding;
        // verify rounding produces exactly 0.3
        let result = collect_float_range(0.1, 0.1, 0.3, true);
        assert_eq!(result[2], 0.3);
    }

    #[test]
    fn float_range_clean_serialization() {
        // Verify all values in a small-step range are clean (no floating-point artifacts)
        let result = collect_float_range(0.0, 0.1, 0.5, true);
        assert_eq!(result.len(), 6);
        for (i, &val) in result.iter().enumerate() {
            let expected = i as f64 * 0.1;
            assert!(
                (val - expected).abs() < 1e-15,
                "at index {i}: expected {expected}, got {val}"
            );
        }
    }

    #[test]
    fn int_range_contains_no_overflow() {
        // `(i64::MIN - 0) % -1` overflows in both debug and release builds
        let down_to_min = IntRange {
            start: 0,
            step: -1,
            end: Bound::Included(i64::MIN),
        };
        assert!(down_to_min.contains(i64::MIN));

        // `i64::MAX - (-5)` overflows `i64`, wrapping to a wrong remainder in release builds:
        // true distance `2^63 + 4 = 9223372036854775812` is divisible by 3,
        // while `2^63 + 2 = 9223372036854775810` is not.
        let up_step_3 = IntRange {
            start: -5,
            step: 3,
            end: Bound::Unbounded,
        };
        assert!(up_step_3.contains(i64::MAX));
        assert!(!up_step_3.contains(i64::MAX - 1));
        assert!(!up_step_3.contains(i64::MAX - 2));

        // Decreasing range crossing zero with negative step:
        // `5 - i64::MIN = 2^63 + 5 ≡ 1 (mod 3)`, `5 - (i64::MIN + 1) = 2^63 + 4 ≡ 0 (mod 3)`.
        let down_step_3 = IntRange {
            start: 5,
            step: -3,
            end: Bound::Unbounded,
        };
        assert!(!down_step_3.contains(i64::MIN));
        assert!(down_step_3.contains(i64::MIN + 1));
        assert!(!down_step_3.contains(i64::MIN + 2));

        // Full i64 span with step 1 / -1 and step == i64::MIN
        let full_up = IntRange {
            start: i64::MIN,
            step: 1,
            end: Bound::Included(i64::MAX),
        };
        assert!(full_up.contains(i64::MAX));

        let full_down = IntRange {
            start: i64::MAX,
            step: -1,
            end: Bound::Included(i64::MIN),
        };
        assert!(full_down.contains(i64::MIN));

        let min_step = IntRange {
            start: i64::MAX,
            step: i64::MIN,
            end: Bound::Unbounded,
        };
        assert!(min_step.contains(i64::MAX));
        assert!(min_step.contains(-1));
        assert!(!min_step.contains(i64::MIN));
    }

    #[test]
    fn int_range_distance_no_overflow() {
        let neg_to_max = IntRange {
            start: -1,
            step: 1,
            end: Bound::Included(i64::MAX),
        };
        assert_eq!(
            neg_to_max.distance(),
            Bound::Included(9_223_372_036_854_775_808)
        );

        let full_inc = IntRange {
            start: i64::MIN,
            step: 1,
            end: Bound::Included(i64::MAX),
        };
        assert_eq!(full_inc.distance(), Bound::Included(u64::MAX));

        let full_exc = IntRange {
            start: i64::MIN,
            step: 1,
            end: Bound::Excluded(i64::MAX),
        };
        assert_eq!(full_exc.distance(), Bound::Excluded(u64::MAX));

        let empty = IntRange {
            start: 5,
            step: -1,
            end: Bound::Included(1),
        };
        assert_eq!(empty.distance(), Bound::Excluded(0));
    }
}
