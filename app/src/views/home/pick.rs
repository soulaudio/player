//! Pure, deterministic selection/sampling for the Home page (no rune, no rand).
//! All picks are a function of (home_seed, library snapshot) so a re-render never
//! re-picks. See the bento-home spec.
#![forbid(unsafe_code)]
