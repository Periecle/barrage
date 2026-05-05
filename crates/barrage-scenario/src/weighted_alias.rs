//! Walker's alias method. O(1) sampling, zero alloc after construction.
//!
//! Adapted to integer weights (the design caps weights at 10000 so f64 is
//! plenty precise).

use rand::RngExt;

#[derive(Debug, Clone)]
pub struct WeightedAlias {
    /// `prob[i]` is the probability of picking `i` directly (vs. its alias).
    prob: Vec<f64>,
    /// `alias[i]` is the alternate index when not picking `i` directly.
    alias: Vec<usize>,
    n: usize,
}

impl WeightedAlias {
    /// Construct from non-negative weights. At least one weight must be > 0.
    pub fn new(weights: &[u32]) -> Self {
        assert!(!weights.is_empty(), "weights must not be empty");
        let n = weights.len();
        let total: f64 = weights.iter().map(|&w| f64::from(w)).sum();
        assert!(total > 0.0, "total weight must be > 0");

        let mut prob = vec![0.0_f64; n];
        let mut alias = vec![0_usize; n];

        // Scale: each P[i] = n * weight[i] / total
        let mut scaled: Vec<f64> = weights
            .iter()
            .map(|&w| n as f64 * f64::from(w) / total)
            .collect();

        let mut small: Vec<usize> = Vec::with_capacity(n);
        let mut large: Vec<usize> = Vec::with_capacity(n);
        for (i, &p) in scaled.iter().enumerate() {
            if p < 1.0 {
                small.push(i);
            } else {
                large.push(i);
            }
        }

        loop {
            let Some(s) = small.pop() else { break };
            let Some(l) = large.pop() else {
                // Floating-point residue — at least one element in `small` is
                // basically 1.0; map it to itself.
                prob[s] = 1.0;
                alias[s] = s;
                break;
            };
            prob[s] = scaled[s];
            alias[s] = l;
            scaled[l] = (scaled[l] + scaled[s]) - 1.0;
            if scaled[l] < 1.0 {
                small.push(l);
            } else {
                large.push(l);
            }
        }
        // Drain remaining to 1.0 (any residue from the loop).
        for i in large.drain(..).chain(small.drain(..)) {
            prob[i] = 1.0;
            alias[i] = i;
        }

        Self { prob, alias, n }
    }

    pub fn sample<R: RngExt + ?Sized>(&self, rng: &mut R) -> usize {
        // No alloc: pick a column then a coin flip in [0, 1).
        let i = rng.random_range(0..self.n);
        let coin: f64 = rng.random_range(0.0_f64..1.0);
        if coin < self.prob[i] {
            i
        } else {
            self.alias[i]
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.n
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand_xoshiro::Xoshiro256PlusPlus;

    fn observed_distribution(weights: &[u32], seed: u64, n_samples: usize) -> Vec<u32> {
        let alias = WeightedAlias::new(weights);
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
        let mut counts = vec![0_u32; weights.len()];
        for _ in 0..n_samples {
            counts[alias.sample(&mut rng)] += 1;
        }
        counts
    }

    #[test]
    fn single_weight_always_picks_zero() {
        let counts = observed_distribution(&[5], 42, 1000);
        assert_eq!(counts[0], 1000);
    }

    #[test]
    fn equal_weights_split_roughly_evenly() {
        let n_samples = 100_000;
        let counts = observed_distribution(&[1, 1, 1, 1], 42, n_samples);
        let expected = (n_samples / 4) as u32;
        for c in &counts {
            // ±2% slack.
            assert!(
                c.abs_diff(expected) < n_samples as u32 / 50,
                "{c} too far from {expected}; counts={counts:?}",
            );
        }
    }

    #[test]
    fn weighted_distribution_70_30_chi_squared_passes() {
        // Goodness-of-fit: 10k draws, weights [70, 30], expected within tolerance.
        let n = 10_000;
        let counts = observed_distribution(&[70, 30], 0xDEAD_BEEF, n);
        let expected = [n as f64 * 0.7, n as f64 * 0.3];
        let chi_sq: f64 = counts
            .iter()
            .zip(expected.iter())
            .map(|(o, e)| {
                let diff = f64::from(*o) - e;
                diff * diff / e
            })
            .sum();
        // χ² critical value at p=0.001 with 1 dof is ~10.83. We want < 10.83 with very
        // high probability.
        assert!(chi_sq < 10.83, "chi-squared = {chi_sq}");
    }

    #[test]
    fn weighted_distribution_skewed_chi_squared_passes() {
        let n = 10_000;
        let weights = [1, 2, 3, 4]; // sum=10 → 10/20/30/40
        let counts = observed_distribution(&weights, 0xCAFE_BABE, n);
        let expected = [
            n as f64 * 0.1,
            n as f64 * 0.2,
            n as f64 * 0.3,
            n as f64 * 0.4,
        ];
        let chi_sq: f64 = counts
            .iter()
            .zip(expected.iter())
            .map(|(o, e)| {
                let diff = f64::from(*o) - e;
                diff * diff / e
            })
            .sum();
        // 3 dof, p=0.001 critical value ≈ 16.27.
        assert!(chi_sq < 16.27, "chi-squared = {chi_sq}");
    }

    #[test]
    fn reproducible_with_seed() {
        let a = observed_distribution(&[3, 7, 2], 12345, 1000);
        let b = observed_distribution(&[3, 7, 2], 12345, 1000);
        assert_eq!(a, b);
    }
}
