//! Thin wrapper over the work-stealing thread pool. The only module that
//! imports `rayon`, so the rest of the crate depends on a two-function API.

use rayon::prelude::*;

/// Apply `f` to every item in parallel; results keep input order.
pub fn map<I, R, F>(items: Vec<I>, f: F) -> Vec<R>
where
    I: Send,
    R: Send,
    F: Fn(I) -> R + Sync + Send,
{
    items.into_par_iter().map(f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_preserves_order() {
        let got = map((0..100).collect(), |i| i * 2);
        assert_eq!(got, (0..100).map(|i| i * 2).collect::<Vec<_>>());
    }
}
