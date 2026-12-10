//! The pure radio ranking engine: score library tracks against a seed of what
//! was just played, then splitmix-sample a batch. No `State` and no `TrackView`
//! here (the caller maps those into `RadioCandidate`s), so the scoring is unit-
//! testable in isolation. Deterministic for a fixed seed (no `rand`; it reuses
//! the home `pick.rs` splitmix sampler). See ADR 0001: the batch becomes a fresh
//! context, it never edits the user's queue.
#![forbid(unsafe_code)]
// Task 2 lands this module pure and unit-tested, but nothing in the non-test
// binary calls it yet: Task 3 wires `RadioCandidate`/`rank_and_sample` into
// `State` as the radio-autoplay batch picker. Until then the whole surface
// (and the `sample_excluding` call it revives in `views::home::pick`) is only
// reachable from `#[test]`, so it reads as dead code to a non-test build.
#![allow(dead_code)]

use std::collections::HashSet;

use crate::views::home::pick::sample_excluding;

/// One library track reduced to the signals the ranker scores on. Keys are
/// pre-hashed by the caller (artist entity key / genre string / decade) so this
/// module stays free of `TrackView` and string handling.
pub(crate) struct RadioCandidate {
    pub artist_key: Option<u64>,
    pub genre_key: Option<u64>,
    pub decade: Option<u16>,
    pub play_count: u32,
    pub skip_count: u32,
    /// A track in the seed set (just played): never returned.
    pub is_seed: bool,
    /// Played very recently: excluded to avoid immediate repeats.
    pub recently_played: bool,
}

/// Which seed signal dominated a pick, for the "why was this picked" tooltip.
/// Mirrors the score weights' precedence (artist beats genre beats decade), so
/// the reason a track is shown matches why it actually ranked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RadioReason {
    Artist,
    Genre,
    Decade,
}

/// Score weights. Same artist dominates, then genre, then decade; play-count is a
/// mild boost and skips a mild penalty. Tuned by feel, not sacred.
const W_ARTIST: i32 = 100;
const W_GENRE: i32 = 40;
const W_DECADE: i32 = 15;

/// The seed component that best explains a candidate, highest-weighted match
/// first. `None` when nothing in the seed matched (it rode in on play-count
/// alone), so the caller can simply show no reason rather than a misleading one.
fn dominant_reason(
    c: &RadioCandidate,
    seed_artists: &HashSet<u64>,
    seed_genres: &HashSet<u64>,
    seed_decades: &HashSet<u16>,
) -> Option<RadioReason> {
    if c.artist_key.is_some_and(|k| seed_artists.contains(&k)) {
        Some(RadioReason::Artist)
    } else if c.genre_key.is_some_and(|k| seed_genres.contains(&k)) {
        Some(RadioReason::Genre)
    } else if c.decade.is_some_and(|d| seed_decades.contains(&d)) {
        Some(RadioReason::Decade)
    } else {
        None
    }
}

fn score(
    c: &RadioCandidate,
    seed_artists: &HashSet<u64>,
    seed_genres: &HashSet<u64>,
    seed_decades: &HashSet<u16>,
) -> i32 {
    let mut s = 0;
    if c.artist_key.is_some_and(|k| seed_artists.contains(&k)) {
        s += W_ARTIST;
    }
    if c.genre_key.is_some_and(|k| seed_genres.contains(&k)) {
        s += W_GENRE;
    }
    if c.decade.is_some_and(|d| seed_decades.contains(&d)) {
        s += W_DECADE;
    }
    // Mild history shaping: a few points per play, capped; skips subtract.
    s += (c.play_count.min(5) as i32) * 2;
    s -= (c.skip_count.min(10) as i32) * 3;
    s
}

/// Rank `candidates` against the seed and return up to `k` indices into
/// `candidates`, best matches first then splitmix-sampled within the eligible
/// pool for variety. Never returns a seed or recently-played index.
pub(crate) fn rank_and_sample(
    seed_artists: &HashSet<u64>,
    seed_genres: &HashSet<u64>,
    seed_decades: &HashSet<u16>,
    candidates: &[RadioCandidate],
    seed: u64,
    k: usize,
) -> Vec<usize> {
    // Eligible pool: not a seed, not recently played, and actually similar
    // (score > 0, so a library-wide dissimilar track is not dragged in).
    let mut eligible: Vec<(usize, i32)> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.is_seed && !c.recently_played)
        .map(|(i, c)| (i, score(c, seed_artists, seed_genres, seed_decades)))
        .filter(|(_, sc)| *sc > 0)
        .collect();
    // Highest score first; ties broken by index for determinism.
    eligible.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    // Take a generous top slice by score, then splitmix-sample within it so the
    // batch is varied run-to-run (by seed) without ever being dissimilar.
    let pool: Vec<usize> = eligible.iter().map(|(i, _)| *i).collect();
    if pool.len() <= k {
        return pool;
    }
    // Sample k positions from the ranked pool, biased to the top by taking the
    // first `top` and sampling the rest. Simpler + deterministic: sample k of the
    // top `3*k` ranked candidates via the shared splitmix sampler.
    let top = (3 * k).min(pool.len());
    let picked = sample_excluding(seed, top, k, &HashSet::new());
    picked.into_iter().map(|p| pool[p]).collect()
}

/// [`rank_and_sample`], but each returned index is paired with the seed component
/// that best explains the pick (artist / genre / decade), so the caller can tell
/// the user WHY a track is in the radio. Selection is identical to
/// `rank_and_sample`; only the per-pick reason is attached.
pub(crate) fn rank_and_sample_with_reasons(
    seed_artists: &HashSet<u64>,
    seed_genres: &HashSet<u64>,
    seed_decades: &HashSet<u16>,
    candidates: &[RadioCandidate],
    seed: u64,
    k: usize,
) -> Vec<(usize, Option<RadioReason>)> {
    rank_and_sample(seed_artists, seed_genres, seed_decades, candidates, seed, k)
        .into_iter()
        .map(|i| {
            (
                i,
                dominant_reason(&candidates[i], seed_artists, seed_genres, seed_decades),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn cand(artist: u64, genre: u64, decade: u16) -> RadioCandidate {
        RadioCandidate {
            artist_key: Some(artist),
            genre_key: Some(genre),
            decade: Some(decade),
            play_count: 0,
            skip_count: 0,
            is_seed: false,
            recently_played: false,
        }
    }

    fn seeds() -> (HashSet<u64>, HashSet<u64>, HashSet<u16>) {
        (
            HashSet::from([1]),
            HashSet::from([10]),
            HashSet::from([199]),
        )
    }

    #[test]
    fn same_artist_outranks_same_genre_outranks_unrelated() {
        let (a, g, d) = seeds();
        let c = vec![
            cand(99, 99, 100), // 0: unrelated
            cand(1, 99, 100),  // 1: same artist
            cand(99, 10, 100), // 2: same genre
        ];
        let got = rank_and_sample(&a, &g, &d, &c, 1, 3);
        // Same-artist first, same-genre next, unrelated last (or dropped).
        assert_eq!(got.first(), Some(&1), "same artist ranks first");
        assert_eq!(got.get(1), Some(&2), "same genre ranks above unrelated");
    }

    #[test]
    fn seeds_and_recently_played_are_never_returned() {
        let (a, g, d) = seeds();
        let mut c = vec![cand(1, 10, 199), cand(1, 10, 199), cand(1, 10, 199)];
        c[0].is_seed = true;
        c[1].recently_played = true;
        let got = rank_and_sample(&a, &g, &d, &c, 7, 5);
        assert!(!got.contains(&0), "a seed track is never in the radio");
        assert!(!got.contains(&1), "a recently-played track is excluded");
        assert_eq!(got, vec![2], "only the fresh candidate remains");
    }

    #[test]
    fn skip_heavy_candidates_rank_below_equal_matches() {
        let (a, g, d) = seeds();
        let mut c = vec![cand(1, 10, 199), cand(1, 10, 199)];
        c[1].skip_count = 20; // same match, but the user keeps skipping it
        let got = rank_and_sample(&a, &g, &d, &c, 3, 2);
        assert_eq!(got.first(), Some(&0), "the non-skipped track ranks higher");
    }

    #[test]
    fn reason_reports_the_dominant_matched_component() {
        let (a, g, d) = seeds();
        let c = vec![
            cand(1, 99, 100),  // 0: same artist only -> Artist
            cand(99, 10, 100), // 1: same genre only  -> Genre
        ];
        let got = rank_and_sample_with_reasons(&a, &g, &d, &c, 1, 2);
        let by_idx: std::collections::HashMap<usize, Option<RadioReason>> =
            got.into_iter().collect();
        assert_eq!(
            by_idx.get(&0),
            Some(&Some(RadioReason::Artist)),
            "a same-artist pick is explained by the artist"
        );
        assert_eq!(
            by_idx.get(&1),
            Some(&Some(RadioReason::Genre)),
            "a genre-only pick is explained by the genre"
        );
    }

    #[test]
    fn is_deterministic_for_a_fixed_seed() {
        let (a, g, d) = seeds();
        let c: Vec<_> = (0..50)
            .map(|i| cand(i % 5, i % 7, 100 + (i % 3) as u16))
            .collect();
        let first = rank_and_sample(&a, &g, &d, &c, 42, 10);
        let again = rank_and_sample(&a, &g, &d, &c, 42, 10);
        assert_eq!(first, again, "same seed, same pick");
    }
}
