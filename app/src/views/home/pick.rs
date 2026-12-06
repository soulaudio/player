//! Pure, deterministic selection/sampling for the Home page (no rune, no rand).
//! All picks are a function of (home_seed, library snapshot) so a re-render never
//! re-picks. See the bento-home spec.
#![forbid(unsafe_code)]

use std::collections::HashSet;

/// Odd golden-ratio step; mirrors the backend shuffle's RNG-free seeding.
pub(crate) const HOME_SEED_STEP: u64 = 0x9E37_79B9_7F4A_7C15;

/// splitmix64: a deterministic, well-distributed scramble of `seed`. Pure.
fn mix(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(HOME_SEED_STEP);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Up to `k` distinct indices in `0..len`, deterministic for `seed`. A partial
/// Fisher-Yates over an index vector: pure, no RNG dependency, no duplicates.
pub(crate) fn sample_indices(seed: u64, len: usize, k: usize) -> Vec<usize> {
    let k = k.min(len);
    let mut idx: Vec<usize> = (0..len).collect();
    let mut s = seed;
    for i in 0..k {
        s = mix(s);
        let j = i + (s as usize) % (len - i);
        idx.swap(i, j);
    }
    idx.truncate(k);
    idx
}

/// Up to `k` distinct indices preferring those NOT in `recent` (rediscovery): sample
/// the fresh pool first, then top up from `recent` if the fresh pool is too small.
pub(crate) fn rediscover(seed: u64, len: usize, recent: &HashSet<usize>, k: usize) -> Vec<usize> {
    let fresh: Vec<usize> = (0..len).filter(|i| !recent.contains(i)).collect();
    let stale: Vec<usize> = (0..len).filter(|i| recent.contains(i)).collect();
    // Sample positions WITHIN each pool, then map back to real indices, so the
    // result is distinct and deterministic.
    let mut out: Vec<usize> = sample_indices(seed, fresh.len(), k)
        .into_iter()
        .map(|p| fresh[p])
        .collect();
    if out.len() < k {
        let need = k - out.len();
        out.extend(
            sample_indices(seed ^ 0xDEAD_BEEF, stale.len(), need)
                .into_iter()
                .map(|p| stale[p]),
        );
    }
    out
}

/// Up to `k` distinct indices in `0..len`, deterministic for `seed`, NEVER
/// including an index in `excluded`. Used to keep the Home pick layer's sections
/// mutually disjoint: the band's fallback-big and small-random picks sample
/// this way over the albums the crate-digging band did NOT already take, so no
/// album lands in two sections on one render. Pure: samples positions within the
/// non-excluded pool via [`sample_indices`], then maps back to real indices.
pub(crate) fn sample_excluding(
    seed: u64,
    len: usize,
    k: usize,
    excluded: &HashSet<usize>,
) -> Vec<usize> {
    let pool: Vec<usize> = (0..len).filter(|i| !excluded.contains(i)).collect();
    sample_indices(seed, pool.len(), k)
        .into_iter()
        .map(|p| pool[p])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn sample_is_deterministic_distinct_and_bounded() {
        let a = sample_indices(42, 100, 5);
        let b = sample_indices(42, 100, 5);
        assert_eq!(a, b); // deterministic
        assert_eq!(a.len(), 5);
        let set: HashSet<_> = a.iter().copied().collect();
        assert_eq!(set.len(), 5); // distinct
        assert!(a.iter().all(|&i| i < 100)); // bounded
    }

    #[test]
    fn sample_clamps_and_handles_empty() {
        assert_eq!(sample_indices(1, 3, 10).len(), 3); // k > len clamps
        assert!(sample_indices(1, 0, 4).is_empty()); // empty library
    }

    #[test]
    fn a_different_seed_usually_reshuffles() {
        assert_ne!(sample_indices(1, 100, 8), sample_indices(2, 100, 8));
    }

    #[test]
    fn rediscover_prefers_not_recent_then_fills() {
        let recent: HashSet<usize> = [0, 1, 2].into_iter().collect();
        // The fresh pool (3..10) has 7 candidates, well over k=4, so EVERY pick must
        // come from it: none may land in `recent`.
        let pick = rediscover(7, 10, &recent, 4);
        assert_eq!(pick.len(), 4);
        assert!(
            pick.iter().all(|i| !recent.contains(i)),
            "{pick:?} must avoid the recent set {recent:?} when the fresh pool \
             alone covers k"
        );
        // with no fresh items it falls back to recent, never panics / exceeds len
        let all_recent: HashSet<usize> = (0..5).collect();
        let p2 = rediscover(7, 5, &all_recent, 3);
        assert_eq!(p2.len(), 3);
        assert!(p2.iter().all(|&i| i < 5));
    }

    #[test]
    fn sample_excluding_is_deterministic_distinct_and_bounded() {
        let excluded: HashSet<usize> = [1, 2, 3].into_iter().collect();
        let a = sample_excluding(42, 100, 5, &excluded);
        let b = sample_excluding(42, 100, 5, &excluded);
        assert_eq!(a, b); // deterministic
        assert_eq!(a.len(), 5);
        let set: HashSet<_> = a.iter().copied().collect();
        assert_eq!(set.len(), 5); // distinct
        assert!(a.iter().all(|&i| i < 100)); // bounded
    }

    #[test]
    fn sample_excluding_never_returns_an_excluded_index() {
        let excluded: HashSet<usize> = (0..8).collect();
        let pick = sample_excluding(3, 10, 2, &excluded);
        assert_eq!(pick.len(), 2); // 8..10 has exactly 2 candidates left
        assert!(pick.iter().all(|i| !excluded.contains(i)));
    }

    #[test]
    fn sample_excluding_clamps_when_the_pool_runs_out() {
        // Every index excluded: nothing left to sample, never panics.
        let all: HashSet<usize> = (0..5).collect();
        assert!(sample_excluding(1, 5, 3, &all).is_empty());
        // k exceeds the remaining (non-excluded) pool: clamps instead of panicking.
        let some: HashSet<usize> = [0].into_iter().collect();
        assert_eq!(sample_excluding(1, 5, 10, &some).len(), 4);
    }
}
