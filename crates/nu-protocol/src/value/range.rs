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

    use super::{Range, SliceWindow};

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

            let step = match next {
                Some(next) => next
                    .checked_sub(start)
                    .ok_or(ShellError::CannotCreateRange { span })?,
                None => 1,
            };
            if step < 0 {
                return Err(super::step_counts_down(span));
            }
            // An end below the start counts down, unless the end is negative and the start
            // isn't: a slice reads `1..-1` as counting back from the end of its input.
            if let Some(end) = end
                && end < start
                && (start < 0) == (end < 0)
            {
                return Err(super::end_below_start(span));
            }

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

        pub fn end(&self) -> Bound<i64> {
            self.end
        }

        /// The positions this range selects from a sequence of `len` items, as `slice`,
        /// `str substring` and `bytes at` use it.
        ///
        /// A negative end counts back from the end of the sequence: `-1` is position `len - 1`,
        /// so `1..-1` takes every item but the first. The slice takes the positions from the
        /// start position up to the end position, by the range's step, and skips any that fall
        /// outside the sequence. With no negative end, those are exactly the numbers iterating
        /// the range gives. When the end position comes before the start position, as `1..-2`
        /// does on two items, the slice is empty.
        ///
        /// With `len` set to `usize::MAX`, the window of a range with no negative end fits any
        /// input, however long.
        pub fn slice_window(&self, len: usize) -> SliceWindow {
            // Ranges count up. Only code that builds a range itself can give it another step,
            // and such a range selects nothing.
            if self.step <= 0 || len == 0 {
                return SliceWindow::EMPTY;
            }
            let len = len as i128;
            let step = i128::from(self.step);
            let position = |index: i64| {
                let index = i128::from(index);
                if index < 0 { len + index } else { index }
            };
            let first = position(self.start);
            let last = match self.end {
                Bound::Unbounded => len - 1,
                Bound::Included(end) => position(end).min(len - 1),
                Bound::Excluded(end) => (position(end) - 1).min(len - 1),
            };
            if last < first {
                return SliceWindow::EMPTY;
            }

            // The positions are `first + k * step`. Keep the `k` whose position lies in `0..len`
            // and doesn't pass `last`.
            let lowest_k = ((-first).max(0) + step - 1) / step;
            let highest_k = (last - first).div_euclid(step);
            if lowest_k > highest_k {
                return SliceWindow::EMPTY;
            }
            let low = first + lowest_k * step;
            let high = first + highest_k * step;
            // `0 <= low <= high < len`, so both fit a `usize`. A step too large for a `usize` can
            // only select one position.
            SliceWindow {
                span: low as usize..high as usize + 1,
                step: usize::try_from(step).unwrap_or(usize::MAX),
            }
        }

        /// Whether the range's end lies behind its start, the way the range counts, as in
        /// `1..-1`. Such a range counts nothing, and counting it is an error: it is only built for
        /// a slice, which reads its negative end as counting back from the end.
        pub fn ends_below_start(&self) -> bool {
            match self.end {
                Bound::Included(end) | Bound::Excluded(end) => {
                    (end < self.start && self.step > 0) || (end > self.start && self.step < 0)
                }
                Bound::Unbounded => false,
            }
        }

        /// How many items the range counts through. A range without an end stops at the last
        /// item that fits an `i64`.
        pub fn item_count(&self) -> u128 {
            let start = i128::from(self.start);
            let step = i128::from(self.step);
            let last = match self.end {
                Bound::Included(end) => i128::from(end),
                Bound::Excluded(end) => i128::from(end) - step.signum(),
                Bound::Unbounded if step > 0 => i128::from(i64::MAX),
                Bound::Unbounded => i128::from(i64::MIN),
            };
            let distance = (last - start) * step.signum();
            if distance < 0 {
                0
            } else {
                (distance / step.abs()) as u128 + 1
            }
        }

        /// The item at `index`, counting from 0, or `None` past the last item.
        pub fn item(&self, index: u128) -> Option<i64> {
            if index >= self.item_count() {
                return None;
            }
            // The item lies between the start and the end, so it fits an `i64`.
            Some((i128::from(self.start) + index as i128 * i128::from(self.step)) as i64)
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

    /// The step of a float range written without one, from `start` up to a higher `end`. A
    /// difference under 1 steps by its order of magnitude, so that `0.1..0.3` gives 0.1, 0.2 and
    /// 0.3.
    fn default_step(start: f64, end: f64) -> f64 {
        let diff = end - start;
        if diff < 1.0 {
            10.0_f64.powf(diff.log10().floor())
        } else {
            1.0
        }
    }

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

            // Ranges count up. Float ranges have no slice to count back from the end of, so any
            // end below the start counts down.
            if next.is_some_and(|next| next < start) {
                return Err(super::step_counts_down(span));
            }
            if end.is_some_and(|end| end < start) {
                return Err(super::end_below_start(span));
            }

            let step = match (next, end) {
                (Some(next), _) => next - start,
                (None, Some(end)) => {
                    if end == start {
                        return Err(ShellError::CannotCreateRange { span });
                    }
                    default_step(start, end)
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

        /// Whether the range's end lies behind its start, the way the range counts. Building a
        /// float range never gives one, but code that builds the range itself can.
        pub fn ends_below_start(&self) -> bool {
            match self.end {
                Bound::Included(end) | Bound::Excluded(end) => {
                    (end < self.start && self.step > 0.0) || (end > self.start && self.step < 0.0)
                }
                Bound::Unbounded => false,
            }
        }

        /// Whether iterating the range gives `value`, comparing floats the way `==` does.
        pub fn contains(&self, value: f64) -> bool {
            // Items are close to `start + index * step`, so only the nearest index can match.
            let index = ((value - self.start) / self.step).round();
            if !(0.0..u64::MAX as f64).contains(&index) {
                return false;
            }
            self.item(index as u64).is_some_and(|item| {
                Value::float(item, Span::unknown()) == Value::float(value, Span::unknown())
            })
        }

        /// How many items the range counts through, or `None` for a range without an end.
        /// Iteration stops after this many items.
        pub fn item_count(&self) -> Option<u64> {
            let end = match self.end {
                Bound::Included(end) | Bound::Excluded(end) => end,
                Bound::Unbounded => return None,
            };
            let round_factor = self.round_factor();
            let within = |index: u64| self.within_end(self.compute_item(round_factor, index));
            if !within(0) {
                return Some(0);
            }
            // Items move toward the end in order, so the ones within it come first. Search for
            // the first one past it, starting near where the end lies.
            let mut first_within = 1;
            let mut past_end = (((end - self.start) / self.step) as u64).max(1);
            while within(past_end) {
                if past_end == u64::MAX {
                    return Some(u64::MAX);
                }
                first_within = past_end + 1;
                past_end = past_end.saturating_mul(2);
            }
            while first_within < past_end {
                let middle = first_within + (past_end - first_within) / 2;
                if within(middle) {
                    first_within = middle + 1;
                } else {
                    past_end = middle;
                }
            }
            Some(first_within)
        }

        /// The item at `index`, counting from 0, or `None` past the last item.
        pub fn item(&self, index: u64) -> Option<f64> {
            let item = self.compute_item(self.round_factor(), index);
            match self.item_count() {
                Some(count) => index < count,
                None => self.within_end(item),
            }
            .then_some(item)
        }

        pub fn into_range_iter(self, signals: Signals) -> Iter {
            Iter {
                round_factor: self.round_factor(),
                count: self.item_count(),
                range: self,
                iter: Some(0),
                signals,
            }
        }

        /// The factor iteration rounds items with, so that `0.1..0.3` gives `0.3`, not
        /// `0.30000000000000004`. Only fractional steps round; 0.0 means no rounding.
        fn round_factor(&self) -> f64 {
            if self.step.abs() >= 1.0 || self.step == 0.0 {
                0.0
            } else {
                let precision = (-self.step.abs().log10()).max(0.0).ceil() as i32;
                10.0_f64.powi(precision)
            }
        }

        /// The item at `index`, as iteration computes it, before checking the end.
        fn compute_item(&self, round_factor: f64, index: u64) -> f64 {
            let current = self.start + self.step * index as f64;

            // Snap only tiny floating-point drift (quotient very close to integer).
            let quotient = current / self.step;
            let value = if (quotient - quotient.round()).abs() < 1e-10 {
                quotient.round() * self.step
            } else {
                current
            };

            if round_factor > 0.0 {
                (value * round_factor).round() / round_factor
            } else {
                value
            }
        }

        /// Whether `item` comes before the end. An epsilon tolerance handles floating-point
        /// error in the comparison.
        fn within_end(&self, item: f64) -> bool {
            const EPS: f64 = f64::EPSILON * 100.0;
            match (self.step < 0.0, self.end) {
                (true, Bound::Included(end)) => item + EPS >= end,
                (true, Bound::Excluded(end)) => item - EPS > end,
                (false, Bound::Included(end)) => item <= end + EPS,
                (false, Bound::Excluded(end)) => item < end - EPS,
                (_, Bound::Unbounded) => item.is_finite(),
            }
        }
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
            // Leave out the step a range written without one would get, so `0.1..0.5` prints
            // as written.
            let default_step = match self.end {
                Bound::Included(end) | Bound::Excluded(end) if end > self.start => {
                    default_step(self.start, end)
                }
                _ => 1.0,
            };
            if self.step != default_step {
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
        range: FloatRange,
        round_factor: f64,
        /// The range's [`FloatRange::item_count`], `None` without an end.
        count: Option<u64>,
        iter: Option<u64>,
        signals: Signals,
    }

    impl Iterator for Iter {
        type Item = f64;

        fn next(&mut self) -> Option<Self::Item> {
            let iter = self.iter?;
            let value = self.range.compute_item(self.round_factor, iter);
            let more = match self.count {
                Some(count) => iter < count,
                None => self.range.within_end(value),
            };
            if more && !self.signals.interrupted() {
                self.iter = iter.checked_add(1);
                Some(value)
            } else {
                self.iter = None;
                None
            }
        }
    }
}

/// The positions an [`IntRange`] selects from a sequence, from [`IntRange::slice_window`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceWindow {
    /// From the lowest selected position to one past the highest. Both ends are selected.
    pub span: std::ops::Range<usize>,
    /// The distance between selected positions, at least 1.
    pub step: usize,
}

impl SliceWindow {
    const EMPTY: Self = Self {
        span: 0..0,
        step: 1,
    };

    /// Whether the selected positions have no gaps between them.
    pub fn is_contiguous(&self) -> bool {
        self.step == 1 || self.span.len() <= 1
    }

    /// Whether the slice takes the item at `position`, counting from 0.
    pub fn contains(&self, position: usize) -> bool {
        self.span.contains(&position) && (position - self.span.start).is_multiple_of(self.step)
    }

    /// The items at the selected positions of `items`, which starts at position 0. Lazy, so it
    /// reads no further into `items` than the window reaches. When `items` ends before the window
    /// does, the slice takes the selected positions it has.
    pub fn select<I: IntoIterator>(&self, items: I) -> impl Iterator<Item = I::Item> {
        // The lowest position is selected, so stepping from it hits every selected position.
        items
            .into_iter()
            .take(self.span.end)
            .skip(self.span.start)
            .step_by(self.step)
    }
}

/// The error for a range whose step counts down, like `5..4..1`.
fn step_counts_down(span: Span) -> ShellError {
    ShellError::RangeCountsUp {
        span,
        label: "this range's step counts down".into(),
        help: COUNT_DOWN_HELP.into(),
    }
}

/// The error for a range whose end is below its start, like `5..1`.
fn end_below_start(span: Span) -> ShellError {
    ShellError::RangeCountsUp {
        span,
        label: "this range ends below its start".into(),
        help: COUNT_DOWN_HELP.into(),
    }
}

const COUNT_DOWN_HELP: &str = "To count down, count up and reverse: `1..5 | reverse`.";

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
        let step = next.into().map_or(1, |next| next - start);
        Range::IntRange(IntRange { start, step, end })
    }

    pub fn new_float(
        start: impl Into<Option<f64>>,
        next: impl Into<Option<f64>>,
        end: impl Into<Option<Bound<f64>>>,
    ) -> Self {
        let start = start.into().unwrap_or(0.0);
        let end = end.into().unwrap_or(Bound::Unbounded);
        let step = next.into().map_or(1.0, |next| next - start);
        Range::FloatRange(FloatRange { start, step, end })
    }

    /// Whether `s` is written as a range of number literals, like `-2..` or `-1..-3`, whether or
    /// not those numbers make a range. `-1..-3` is no range, since it counts down, but it is
    /// still written as one.
    pub fn is_literal(s: &str) -> bool {
        parse::is_range_literal(s)
    }

    /// Whether the range's end lies behind its start, as in `1..-1`. Such a range is only built
    /// for a slice, which reads its negative end as counting back from the end, and counting it
    /// is an error (see [`Range::check_countable`]).
    pub fn ends_below_start(&self) -> bool {
        match self {
            Range::IntRange(range) => range.ends_below_start(),
            Range::FloatRange(range) => range.ends_below_start(),
        }
    }

    /// Whether the range's step is positive. Every range [`Range::new`] makes has one, but a
    /// range built another way, such as one a plugin sends, may not.
    fn steps_up(&self) -> bool {
        match self {
            Range::IntRange(range) => range.step() > 0,
            Range::FloatRange(range) => range.step() > 0.0,
        }
    }

    /// Whether the range can be counted: its step is positive and its end isn't below its start.
    pub fn is_countable(&self) -> bool {
        self.steps_up() && !self.ends_below_start()
    }

    /// Whether the range stands for the list of numbers it counts through: it has an end, and
    /// it can be counted.
    pub fn is_list(&self) -> bool {
        self.is_bounded() && self.is_countable()
    }

    /// An error when the range can't be counted, because its end is below its start, as in
    /// `0..-1`, or because its step isn't positive. `span` is where the range came from.
    pub fn check_countable(&self, span: Span) -> Result<(), ShellError> {
        if !self.steps_up() {
            Err(step_counts_down(span))
        } else if self.ends_below_start() {
            Err(ShellError::RangeCountsUp {
                span,
                label: "this range ends below its start, so it can't be counted".into(),
                help: "A negative end only counts back from the end in a slice, as in \
                       `$list | slice 1..-1`. To count to one less than `$n`, use `0..<$n`."
                    .into(),
            })
        } else {
            Ok(())
        }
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

    /// Compare the items two ranges count through the way lists compare, item by item and then
    /// by length, with `==` for each item, so `1..3` and `1.0..3.0` are equal. Two ranges without
    /// an end compare by their ends and step, since counting through both could go on forever.
    /// A range that can't be counted, like `0..-1`, comes after every range that can, and two of
    /// them compare by their ends and step.
    pub fn cmp_items(&self, other: &Range) -> Option<Ordering> {
        match (!self.is_countable(), !other.is_countable()) {
            (true, true) => return Some(self.cmp(other)),
            (true, false) => return Some(Ordering::Greater),
            (false, true) => return Some(Ordering::Less),
            (false, false) => {}
        }
        match (self, other) {
            (Range::IntRange(lhs), Range::IntRange(rhs)) => {
                // The first two items fix the step, so after them only the count can differ.
                for index in 0..2 {
                    match (lhs.item(index), rhs.item(index)) {
                        (None, None) => return Some(Ordering::Equal),
                        (lhs, rhs) if lhs != rhs => return Some(lhs.cmp(&rhs)),
                        _ => {}
                    }
                }
                Some(lhs.item_count().cmp(&rhs.item_count()))
            }
            _ if !self.is_bounded() && !other.is_bounded() => Some(self.cmp(other)),
            // Ranges with the same start and step compute the same items, so only the count can
            // differ.
            (lhs, rhs)
                if let (Some(lhs), Some(rhs)) = (lhs.as_exact_float(), rhs.as_exact_float())
                    && lhs.start == rhs.start
                    && lhs.step == rhs.step =>
            {
                match (lhs.item_count(), rhs.item_count()) {
                    (Some(lhs), Some(rhs)) => Some(lhs.cmp(&rhs)),
                    // Only one has an end, so it runs out first.
                    (Some(_), None) => Some(Ordering::Less),
                    (None, _) => Some(Ordering::Greater),
                }
            }
            _ => {
                let items =
                    |range: &Range| range.into_range_iter(Span::unknown(), Signals::empty());
                items(self).partial_cmp(items(other))
            }
        }
    }

    /// The float range that computes exactly this range's items: a float range itself, or an
    /// int range whose items and step are small enough that float arithmetic on them is exact.
    fn as_exact_float(&self) -> Option<FloatRange> {
        match self {
            Range::FloatRange(range) => Some(*range),
            Range::IntRange(range) => {
                // Up to 2^52, a float holds each item and the quotient by the step closely enough
                // that iterating the float range neither rounds nor snaps an item.
                const EXACT: u64 = 1 << 52;
                let last = range.item(range.item_count().checked_sub(1)?)?;
                (range.start().unsigned_abs() <= EXACT
                    && last.unsigned_abs() <= EXACT
                    && range.step().unsigned_abs() <= 1 << 32)
                    .then(|| FloatRange::from(*range))
            }
        }
    }

    /// The numbers the range counts through. A range that can't be counted (see
    /// [`Range::check_countable`]) gives its error as the only item, so a consumer that can't
    /// return an error still doesn't take it for an empty list.
    pub fn into_range_iter(self, span: Span, signals: Signals) -> Iter {
        if let Err(error) = self.check_countable(span) {
            return Iter::Error(Some(Value::error(error, span)));
        }
        match self {
            Range::IntRange(range) => Iter::Int(range.into_range_iter(signals), span),
            Range::FloatRange(range) => Iter::Float(range.into_range_iter(signals), span),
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

/// Iterates a [`Range`] as [`Value`]s.
pub enum Iter {
    Int(int_range::Iter, Span),
    Float(float_range::Iter, Span),
    /// The error of a range that can't be counted, given once.
    Error(Option<Value>),
}

impl Iterator for Iter {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Iter::Int(iter, span) => iter.next().map(|val| Value::int(val, *span)),
            Iter::Float(iter, span) => iter.next().map(|val| Value::float(val, *span)),
            Iter::Error(error) => error.take(),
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

    /// Whether `s` is written as a range of number literals, like `-2..` or `-1..-3`, whether or
    /// not those numbers make a range.
    pub(super) fn is_range_literal(s: &str) -> bool {
        components
            .parse(s)
            .is_ok_and(|components| components.start.is_some() || components.end.is_some())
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

    fn int_range(source: &str) -> IntRange {
        match source.parse::<Range>() {
            Ok(Range::IntRange(range)) => range,
            other => panic!("{source} is not an int range: {other:?}"),
        }
    }

    /// A float range counts its items without iterating, and the count is what iterating gives.
    #[rstest::rstest]
    #[case("0.1..0.5", 5)]
    #[case("0.1..<0.5", 4)]
    #[case("0.0..0.3..2.0", 7)]
    #[case("0.0..0.25..1.0", 5)]
    #[case("0.0..0.5..<2.0", 4)]
    #[case("0.0..1.5..<2.0", 2)]
    #[case("0.0..1.0", 2)]
    #[case("1.0..3.0", 3)]
    #[case("0.1..0.2..<0.5", 4)]
    #[case("-1.0..-0.9..0.0", 11)]
    fn float_range_item_count(#[case] source: &str, #[case] expected: u64) {
        let Ok(Range::FloatRange(range)) = source.parse::<Range>() else {
            panic!("{source} is not a float range");
        };
        assert_eq!(range.item_count(), Some(expected));
        assert_eq!(
            range.into_range_iter(Signals::empty()).count() as u64,
            expected
        );
        if let Some(last) = expected.checked_sub(1) {
            assert_eq!(
                range.item(last),
                range.into_range_iter(Signals::empty()).last()
            );
        }
        assert_eq!(range.item(expected), None);
    }

    /// An int range compared with a float range takes a shortcut when float arithmetic on its
    /// items is exact. Near the limits of that shortcut, it agrees with comparing the items.
    #[rstest::rstest]
    #[case(0, 1, 3)]
    #[case((1 << 52) - 6, 1, 3)]
    #[case((1 << 52) - 3, 1, 4)]
    #[case(1, 1 << 32, 3)]
    #[case(1 + (1 << 32) * ((1 << 20) - 3), 1 << 32, 3)]
    #[case(7, 3, 5)]
    #[case(-(1 << 52), 3, 4)]
    #[case(-(1 << 52) - 3, 3, 4)]
    fn int_and_float_ranges_compare_like_their_items(
        #[case] start: i64,
        #[case] step: i64,
        #[case] count: i64,
    ) {
        let last = start + step * (count - 1);
        let int = Range::new_int(start, start + step, Bound::Included(last));
        let items = |range: &Range| -> Vec<Value> {
            range
                .into_range_iter(Span::unknown(), Signals::empty())
                .collect()
        };
        // The same items, one fewer, one more, and starting one step later, as floats.
        for (from, to) in [(0, 0), (0, -1), (0, 1), (1, 0)] {
            let float = Range::new_float(
                (start + step * from) as f64,
                (start + step * (from + 1)) as f64,
                Bound::Included((last + step * to) as f64),
            );
            for (lhs, rhs) in [(&int, &float), (&float, &int)] {
                assert_eq!(
                    lhs.cmp_items(rhs),
                    items(lhs).partial_cmp(&items(rhs)),
                    "{lhs:?} and {rhs:?}"
                );
            }
        }
    }

    #[test]
    fn float_range_item_count_does_not_iterate() {
        let Range::FloatRange(range) = Range::new_float(0.0, None, Bound::Included(1e12)) else {
            panic!("not a float range");
        };
        assert_eq!(range.item_count(), Some(1_000_000_000_001));
        assert_eq!(range.item(1_000_000_000_000), Some(1e12));
    }

    /// Build a range the way a range literal does: `start..next..end`, or `start..end` without
    /// a `next`.
    fn build(
        start: Option<f64>,
        next: Option<f64>,
        end: Option<f64>,
        float: bool,
    ) -> Result<Range, ShellError> {
        let value = |number: Option<f64>| match number {
            Some(number) if float => Value::test_float(number),
            Some(number) => Value::test_int(number as i64),
            None => Value::test_nothing(),
        };
        Range::new(
            value(start),
            value(next),
            value(end),
            RangeInclusion::Inclusive,
            Span::test_data(),
        )
    }

    /// Ranges count up. A range that counts down is an error, except for a negative end after a
    /// start that isn't negative, which a slice counts back from the end of its input.
    #[rstest::rstest]
    #[case(Some(1.0), None, Some(5.0), false, Ok(false))]
    #[case(Some(1.0), None, Some(1.0), false, Ok(false))]
    #[case(Some(0.0), Some(2.0), Some(8.0), false, Ok(false))]
    #[case(Some(-3.0), None, Some(-1.0), false, Ok(false))]
    #[case(Some(-1.0), None, Some(0.0), false, Ok(false))]
    #[case(Some(5.0), None, Some(1.0), false, Err(()))]
    #[case(Some(1.0), None, Some(0.0), false, Err(()))]
    #[case(Some(-1.0), None, Some(-3.0), false, Err(()))]
    #[case(Some(5.0), Some(4.0), Some(1.0), false, Err(()))]
    #[case(Some(5.0), Some(4.0), None, false, Err(()))]
    #[case(Some(0.0), Some(-1.0), Some(-5.0), false, Err(()))]
    // Built for a slice, but it can't be counted.
    #[case(Some(1.0), None, Some(-1.0), false, Ok(true))]
    #[case(Some(0.0), None, Some(-1.0), false, Ok(true))]
    #[case(None, None, Some(-3.0), false, Ok(true))]
    #[case(Some(0.0), Some(2.0), Some(-1.0), false, Ok(true))]
    // Float ranges have no slice to count back from the end of.
    #[case(Some(0.5), None, Some(2.0), true, Ok(false))]
    #[case(Some(2.0), None, Some(1.0), true, Err(()))]
    #[case(Some(1.0), None, Some(-1.0), true, Err(()))]
    #[case(Some(1.0), Some(0.5), Some(0.0), true, Err(()))]
    fn ranges_count_up(
        #[case] start: Option<f64>,
        #[case] next: Option<f64>,
        #[case] end: Option<f64>,
        #[case] float: bool,
        #[case] expected: Result<bool, ()>,
    ) {
        match (build(start, next, end, float), expected) {
            (Ok(range), Ok(ends_below_start)) => {
                assert_eq!(range.ends_below_start(), ends_below_start, "{range:?}");
                assert_eq!(
                    range.check_countable(Span::test_data()).is_err(),
                    ends_below_start
                );
            }
            (Err(ShellError::RangeCountsUp { .. }), Err(())) => {}
            (built, expected) => {
                panic!("{start:?}..{next:?}..{end:?}: {built:?}, not {expected:?}")
            }
        }
    }

    /// Iterating a range that can't be counted gives its error, not an empty list.
    #[test]
    fn uncountable_range_iterates_to_its_error() {
        let Ok(range) = build(Some(0.0), None, Some(-1.0), false) else {
            panic!("`0..-1` builds");
        };
        let items: Vec<Value> = range
            .into_range_iter(Span::test_data(), Signals::empty())
            .collect();
        assert!(
            matches!(items.as_slice(), [Value::Error { .. }]),
            "{items:?}"
        );
    }

    /// `Range` deserializes from its text, through `Range::new`, so a range that counts down is
    /// refused there.
    #[test]
    fn deserializing_range_text_that_counts_down_is_refused() {
        for text in ["5..1", "5..4..1", "2.0..1.0"] {
            let json = format!("{text:?}");
            assert!(serde_json::from_str::<Range>(&json).is_err(), "{text}");
        }
        assert!(serde_json::from_str::<Range>(r#""1..-1""#).is_ok());
    }

    /// `Range::new_int`, `Range::new_float` and the field-by-field `Deserialize` of `IntRange`
    /// take any step. A range whose step isn't positive can't be counted, and isn't a list.
    #[rstest::rstest]
    #[case::int_step_down(Range::new_int(5, Some(4), Some(Bound::Included(1))))]
    #[case::int_step_down_past_end(Range::new_int(1, Some(0), Some(Bound::Included(5))))]
    #[case::int_step_zero(Range::new_int(1, Some(1), Some(Bound::Included(5))))]
    #[case::unbounded_step_down(Range::new_int(5, Some(4), None))]
    #[case::float_step_down(Range::new_float(2.0, Some(1.5), Some(Bound::Included(0.0))))]
    #[case::deserialized_fields(Range::IntRange(
        serde_json::from_str(r#"{"start":5,"step":-1,"end":{"Included":1}}"#)
            .expect("the fields deserialize")
    ))]
    fn range_stepping_down_cant_be_counted(#[case] range: Range) {
        assert!(!range.is_countable(), "{range:?}");
        assert!(!range.is_list(), "{range:?}");
        assert!(matches!(
            range.check_countable(Span::test_data()),
            Err(ShellError::RangeCountsUp { .. })
        ));
        let items: Vec<Value> = range
            .into_range_iter(Span::test_data(), Signals::empty())
            .collect();
        assert!(
            matches!(items.as_slice(), [Value::Error { .. }]),
            "{items:?}"
        );
    }

    /// The letters of `input` that `range` selects as a slice.
    fn slice_letters(input: &str, range: &str) -> String {
        let letters: Vec<char> = input.chars().collect();
        int_range(range)
            .slice_window(letters.len())
            .select(letters)
            .collect()
    }

    #[rstest::rstest]
    #[case("1..3", "bcd")]
    #[case("3..3", "d")]
    #[case("0..<0", "")]
    #[case("3..10", "de")]
    #[case("7..9", "")]
    #[case("2..", "cde")]
    #[case("..2", "abc")]
    #[case("-2..", "de")]
    #[case("-3..-1", "cde")]
    #[case("-10..-4", "ab")]
    #[case("-9..-7", "")]
    // A negative end counts back from the end.
    #[case("1..-1", "bcde")]
    #[case("1..<-1", "bcd")]
    #[case("0..-1", "abcde")]
    #[case("..-3", "abc")]
    #[case("-3..4", "cde")]
    // Ends that resolve to a start after the end select nothing.
    #[case("-1..0", "")]
    #[case("-1..<0", "")]
    #[case("3..-4", "")]
    // Steps pick every step-th position from the start, and positions outside the input are
    // skipped, not moved inside it.
    #[case("0..2..4", "ace")]
    #[case("1..3..9", "bd")]
    #[case("-8..-6..", "bd")]
    #[case("0..2..-1", "ace")]
    #[case("-5..-3..-1", "ace")]
    fn int_range_slice_window(#[case] range: &str, #[case] expected: &str) {
        assert_eq!(slice_letters("abcde", range), expected);
    }

    /// With no negative end, a slice takes exactly the positions iterating the range gives
    /// that exist in the input.
    #[rstest::rstest]
    #[case("0..4")]
    #[case("1..<3")]
    #[case("0..2..4")]
    #[case("1..3..9")]
    #[case("7..9")]
    #[case("2..")]
    #[case("0..<0")]
    fn int_range_slice_window_agrees_with_iteration(#[case] range: &str) {
        let letters: Vec<char> = "abcde".chars().collect();
        let iterated: String = int_range(range)
            .into_range_iter(Signals::empty())
            .take(20)
            .filter_map(|index| usize::try_from(index).ok().and_then(|i| letters.get(i)))
            .collect();
        assert_eq!(slice_letters("abcde", range), iterated);
    }

    /// Int ranges of every shape a range literal can build: each start and end from -7 to 7,
    /// inclusive and exclusive, and no end, with steps from 1 to 3.
    fn every_int_range() -> impl Iterator<Item = IntRange> {
        (-7..=7).flat_map(|start| {
            (1..=3).flat_map(move |step| {
                (-7..=7)
                    .flat_map(|end| [Bound::Included(end), Bound::Excluded(end)])
                    .chain([Bound::Unbounded])
                    .filter_map(move |end| {
                        let value = |number: Option<i64>| {
                            number.map_or_else(Value::test_nothing, Value::test_int)
                        };
                        let (end_value, inclusion) = match end {
                            Bound::Included(end) => (Some(end), RangeInclusion::Inclusive),
                            Bound::Excluded(end) => (Some(end), RangeInclusion::RightExclusive),
                            Bound::Unbounded => (None, RangeInclusion::Inclusive),
                        };
                        IntRange::new(
                            value(Some(start)),
                            value(Some(start + step)),
                            value(end_value),
                            inclusion,
                            Span::test_data(),
                        )
                        .ok()
                    })
            })
        })
    }

    /// The positions a slice of `len` items takes, from iteration alone: resolve negative ends
    /// against `len`, iterate from the start position up to the end position by the step, and
    /// keep the positions inside the input. With no negative end, that is iterating the range.
    fn positions_by_iteration(range: IntRange, len: usize) -> Vec<usize> {
        let position = |index: i64| if index < 0 { len as i64 + index } else { index };
        let resolved = IntRange {
            start: position(range.start),
            step: range.step,
            end: range.end.map(position),
        };
        resolved
            .into_range_iter(Signals::empty())
            // Far enough to pass every position of a short input.
            .take(64)
            .filter_map(|index| usize::try_from(index).ok().filter(|index| *index < len))
            .collect()
    }

    /// `select` and `contains` both take the positions iteration gives, for ranges of every
    /// shape and short inputs.
    #[test]
    fn slice_window_takes_the_positions_iteration_gives() {
        for range in every_int_range() {
            for len in 0..=6 {
                let window = range.slice_window(len);
                let expected = positions_by_iteration(range, len);
                assert_eq!(
                    window.select(0..len).collect::<Vec<_>>(),
                    expected,
                    "{range:?} on {len} items"
                );
                let contained: Vec<usize> = (0..len).filter(|p| window.contains(*p)).collect();
                assert_eq!(contained, expected, "{range:?} on {len} items");
                assert_eq!(
                    window.is_contiguous(),
                    expected.windows(2).all(|pair| pair[1] - pair[0] == 1),
                    "{range:?} on {len} items"
                );

                // Without negative ends, the window doesn't depend on the length.
                if !range.is_relative() {
                    assert_eq!(
                        range
                            .slice_window(usize::MAX)
                            .select(0..len)
                            .collect::<Vec<_>>(),
                        expected,
                        "{range:?} on {len} items"
                    );
                }
            }
        }
    }

    #[rstest::rstest]
    #[case("xy", "1..-2", "")]
    #[case("a", "1..-1", "")]
    #[case("ab", "1..<-1", "")]
    #[case("\"\"", "1..-2", "")]
    #[case("", "0..-1", "")]
    #[case("", "-3..-1", "")]
    fn int_range_slice_window_short_input(
        #[case] input: &str,
        #[case] range: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(slice_letters(input, range), expected);
    }

    #[test]
    fn int_range_slice_window_no_overflow() {
        let window = |start, step, end| IntRange { start, step, end }.slice_window(5);
        assert_eq!(window(i64::MIN, 1, Bound::Included(i64::MAX)).span, 0..5);
        assert_eq!(window(0, i64::MAX, Bound::Included(i64::MAX)).span, 0..1);
        assert_eq!(window(i64::MIN, i64::MAX, Bound::Unbounded).span, 4..5);
        assert!(window(i64::MAX, 1, Bound::Included(-1)).span.is_empty());
        assert!(window(0, 1, Bound::Included(i64::MIN)).span.is_empty());
        let everything = IntRange {
            start: 0,
            step: 1,
            end: Bound::Unbounded,
        };
        assert_eq!(everything.slice_window(usize::MAX).span, 0..usize::MAX);
    }

    /// Only code that builds a range itself can give it a step that doesn't count up, and the
    /// slice then selects nothing.
    #[test]
    fn int_range_slice_window_step_not_counting_up_is_empty() {
        for (start, step, end) in [(4, -1, 0), (0, -1, -1), (-1, -1, -5), (0, 0, 3)] {
            let range = IntRange {
                start,
                step,
                end: Bound::Included(end),
            };
            assert!(range.slice_window(5).span.is_empty(), "{range:?}");
        }
    }

    #[rstest::rstest]
    #[case("1..5", 5)]
    #[case("1..<5", 4)]
    #[case("1..<1", 0)]
    #[case("0..2..9", 5)]
    #[case("1..-1", 0)]
    #[case("0..", i64::MAX as u128 + 1)]
    fn int_range_item_count(#[case] range: &str, #[case] expected: u128) {
        assert_eq!(int_range(range).item_count(), expected);
    }

    #[test]
    fn int_range_item_count_full_span() {
        let full = IntRange {
            start: i64::MIN,
            step: 1,
            end: Bound::Included(i64::MAX),
        };
        assert_eq!(full.item_count(), u64::MAX as u128 + 1);
    }

    #[rstest::rstest]
    #[case("-2..", true)]
    #[case("-1..-3", true)]
    #[case("5..1", true)]
    #[case("0.5..-1.0", true)]
    #[case("-x..", false)]
    #[case("..", false)]
    #[case("-1", false)]
    fn range_literal_syntax(#[case] word: &str, #[case] expected: bool) {
        assert_eq!(Range::is_literal(word), expected);
    }
}
