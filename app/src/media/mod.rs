//! The app-side media slice: a thin GPU/texture-cache wrapper (`store_wrapper`) over core's
//! `soul-audio-media` MediaStore, plus the one-time legacy-cover migration. All decode, caching,
//! retrieval, and generated art live in core now; this module only adds the rune texture upload.
//! `pool` is a generic bounded priority worker pool that outlived the old decode pipeline; its
//! one remaining consumer is `crate::warm`'s off-thread browse-model builder.
#![forbid(unsafe_code)]

pub(crate) mod eink_export;
mod gif_crop;
pub(crate) mod legacy_migrate;
pub(crate) mod pool;
pub(crate) mod store_wrapper;

// Still under the V2-suffixed aliases during the migration; a later step renames the `media`
// State field to `media` and drops the suffixes.
pub(crate) use gif_crop::crop_gif_to_temp;
pub(crate) use soul_player_host::media::DisplaySize;
pub(crate) use soul_player_host::media::{MediaEntity, MediaRequest};
pub(crate) use store_wrapper::MediaCache;
pub(crate) use store_wrapper::MediaFrame;
