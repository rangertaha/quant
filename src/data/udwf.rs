//! DataFusion window functions over the *same* indicator implementations the
//! live loop uses.
//!
//! The point is not convenience. If research SQL and the trading loop each had
//! their own EMA, they would agree today and drift apart later — different
//! seeding, different warm-up, an off-by-one in the smoothing constant. The
//! divergence would be invisible, because both look correct in isolation.
//!
//! So there is one implementation and two access paths, and the wrapper is
//! generic: a hand-written, divergent window function has nowhere to live.

use std::any::Any;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Float64Array};
use arrow::datatypes::{DataType, Field, FieldRef, Float64Type};
use datafusion::common::Result as DFResult;
use datafusion::logical_expr::function::{PartitionEvaluatorArgs, WindowUDFFieldArgs};
use datafusion::logical_expr::{PartitionEvaluator, Signature, Volatility, WindowUDFImpl};

use crate::data::indicators::Indicator;

/// Wraps any [`Indicator`] as a DataFusion window function.
///
/// TEACHES (Rust): a generic over `T: Indicator` means adding an indicator
/// gives you the SQL form for free — and, more importantly, makes writing a
/// second, divergent implementation impossible. There is no place to put one.
pub struct IncrementalUdwf<T: Indicator + Default + Send + Sync + 'static> {
    name: String,
    signature: Signature,
    _marker: std::marker::PhantomData<T>,
}

impl<T: Indicator + Default + Send + Sync + 'static> std::fmt::Debug for IncrementalUdwf<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncrementalUdwf")
            .field("name", &self.name)
            .finish()
    }
}

// DataFusion requires Eq + Hash on a UDWF so it can compare and cache plans.
// Identity is the NAME: two wrappers over the same indicator are the same
// function. PhantomData carries no state to compare.
impl<T: Indicator + Default + Send + Sync + 'static> PartialEq for IncrementalUdwf<T> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl<T: Indicator + Default + Send + Sync + 'static> Eq for IncrementalUdwf<T> {}
impl<T: Indicator + Default + Send + Sync + 'static> std::hash::Hash for IncrementalUdwf<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl<T: Indicator + Default + Send + Sync + 'static> IncrementalUdwf<T> {
    pub fn new(name: impl Into<String>) -> Self {
        IncrementalUdwf {
            name: name.into(),
            signature: Signature::exact(vec![DataType::Float64], Volatility::Immutable),
            _marker: std::marker::PhantomData,
        }
    }
}

impl<T: Indicator + Default + Send + Sync + 'static> WindowUDFImpl for IncrementalUdwf<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn partition_evaluator(
        &self,
        _args: PartitionEvaluatorArgs,
    ) -> DFResult<Box<dyn PartitionEvaluator>> {
        Ok(Box::new(IncrementalEvaluator::<T>::default()))
    }

    fn field(&self, args: WindowUDFFieldArgs) -> DFResult<FieldRef> {
        Ok(Arc::new(Field::new(args.name(), DataType::Float64, true)))
    }
}

#[derive(Default)]
struct IncrementalEvaluator<T: Indicator + Default + Send + Sync> {
    _marker: std::marker::PhantomData<T>,
}

impl<T: Indicator + Default + Send + Sync> std::fmt::Debug for IncrementalEvaluator<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IncrementalEvaluator")
    }
}

impl<T: Indicator + Default + Send + Sync + 'static> PartitionEvaluator
    for IncrementalEvaluator<T>
{
    /// Evaluate a whole partition by replaying it through a fresh indicator.
    ///
    /// A new instance per partition is the contract: the live struct never
    /// crosses a `PARTITION BY` boundary, so neither may this. Reusing one
    /// across symbols would leak state between instruments — and would show up
    /// only as slightly wrong numbers.
    fn evaluate_all(&mut self, values: &[ArrayRef], num_rows: usize) -> DFResult<ArrayRef> {
        let input = values[0].as_primitive::<Float64Type>();
        let mut indicator = T::default();

        let out: Float64Array = (0..num_rows)
            .map(|i| {
                if input.is_null(i) {
                    None
                } else {
                    indicator.update(input.value(i))
                }
            })
            .collect();

        Ok(Arc::new(out))
    }

    fn uses_window_frame(&self) -> bool {
        false
    }

    fn include_rank(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::indicators::{Ema, Indicator, Sma};

    /// Default impls so the generic wrapper can construct them per partition.
    struct Sma20(Sma);
    impl Default for Sma20 {
        fn default() -> Self {
            Sma20(Sma::new(20))
        }
    }
    impl Indicator for Sma20 {
        fn update(&mut self, v: f64) -> Option<f64> {
            self.0.update(v)
        }
        fn reset(&mut self) {
            self.0.reset()
        }
        fn is_converged(&self) -> bool {
            self.0.is_converged()
        }
    }

    struct Ema12(Ema);
    impl Default for Ema12 {
        fn default() -> Self {
            Ema12(Ema::new(12))
        }
    }
    impl Indicator for Ema12 {
        fn update(&mut self, v: f64) -> Option<f64> {
            self.0.update(v)
        }
        fn reset(&mut self) {
            self.0.reset()
        }
        fn is_converged(&self) -> bool {
            self.0.is_converged()
        }
    }

    fn series(n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| 100.0 + (i as f64 / 13.0).sin() * 20.0 + (i as f64 / 100.0) * 5.0)
            .collect()
    }

    /// Run a partition through the evaluator, exactly as DataFusion would.
    fn via_udwf<T: Indicator + Default + Send + Sync + 'static>(input: &[f64]) -> Vec<Option<f64>> {
        let mut ev = IncrementalEvaluator::<T>::default();
        let arr: ArrayRef = Arc::new(Float64Array::from(input.to_vec()));
        let out = ev.evaluate_all(&[arr], input.len()).unwrap();
        let out = out.as_primitive::<Float64Type>();
        (0..out.len())
            .map(|i| out.is_valid(i).then(|| out.value(i)))
            .collect()
    }

    fn via_incremental<T: Indicator + Default + Send + Sync>(input: &[f64]) -> Vec<Option<f64>> {
        let mut ind = T::default();
        input.iter().map(|v| ind.update(*v)).collect()
    }

    /// **The M2 gate.** Exact bit-equality, not a tolerance — both paths run
    /// identical operations in identical order, so anything less would permit
    /// exactly the divergence this exists to catch.
    #[test]
    fn sma_udwf_equals_the_incremental_implementation_bit_for_bit() {
        let input = series(500);
        let a = via_udwf::<Sma20>(&input);
        let b = via_incremental::<Sma20>(&input);
        assert_eq!(a.len(), b.len());
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert_eq!(x, y, "row {i} differs: udwf {x:?} vs incremental {y:?}");
        }
    }

    #[test]
    fn ema_udwf_equals_the_incremental_implementation_bit_for_bit() {
        let input = series(500);
        assert_eq!(via_udwf::<Ema12>(&input), via_incremental::<Ema12>(&input));
    }

    /// A fresh indicator per partition. Reusing one across symbols would leak
    /// state between instruments and show up only as slightly wrong numbers.
    #[test]
    fn each_partition_starts_from_a_clean_indicator() {
        let input = series(100);
        let first = via_udwf::<Sma20>(&input);
        let second = via_udwf::<Sma20>(&input);
        assert_eq!(first, second, "partitions must not share state");
    }

    #[test]
    fn unconverged_rows_are_null_in_both_paths() {
        let input = series(30);
        let a = via_udwf::<Sma20>(&input);
        let b = via_incremental::<Sma20>(&input);
        assert!(a[0].is_none() && b[0].is_none());
        assert!(a[..19].iter().all(|v| v.is_none()), "sma(20) warms for 19");
        assert!(a[19].is_some());
    }
}
