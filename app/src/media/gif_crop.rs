//! Frame-preserving crop/re-encode for animated GIF covers. Lives in the media
//! module (the one allowed image decoder) so the arch guard stays satisfied.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;

/// Fastest GIF palette-quantization setting (`image`'s speed is 1..=30; 30 = fastest / coarsest).
/// A cover is a small looping thumbnail, so the coarsest NeuQuant is fine, and the slowest setting
/// (`GifEncoder::new`, speed 1) samples every pixel and pinned the UI thread for minutes even on a
/// short cover GIF.
const GIF_ENCODE_SPEED: i32 = 30;

/// Total decoded-pixel budget (`frames * out^2`) for one re-encoded cover. The re-encode runs
/// synchronously on the caller's thread and its palette-quantization cost scales with total pixels,
/// so a many-frame or high-res GIF must not be processed at the full requested size. Above this the
/// per-frame side is shrunk to fit. ~24 Mpx is ~90 frames at 512 px.
const GIF_PIXEL_BUDGET: u64 = 24 * 1024 * 1024;

/// A re-encoded cover never shrinks below this per-frame side, however many frames the source has.
const GIF_MIN_SIDE: u32 = 64;

/// Decode every frame of the source GIF (frames are composited to full canvas by the decoder),
/// crop each to the `side`-pixel square at (`sx`, `sy`), resize to a square no larger than `out_px`
/// (shrunk further when the frame count would blow [`GIF_PIXEL_BUDGET`]), and re-encode a looping
/// animated GIF at the fastest palette speed. Returns the temp path, or `None` if the source does
/// not decode as a GIF. Runs synchronously, so the output is bounded to keep a cover re-encode
/// brief: at the full 1024 px still size with the slowest encoder a 13-frame cover GIF pinned the
/// UI thread for minutes.
pub(crate) fn crop_gif_to_temp(
    source: &Path,
    sx: u32,
    sy: u32,
    side: u32,
    out_px: u32,
) -> Option<PathBuf> {
    let reader = BufReader::new(File::open(source).ok()?);
    let decoder = GifDecoder::new(reader).ok()?;
    let frames = decoder.into_frames().collect_frames().ok()?;
    if frames.is_empty() {
        return None;
    }
    // Shrink the per-frame side so `frames * out^2` fits the pixel budget. A short GIF keeps
    // `out_px`; a long one scales down, so the synchronous re-encode stays bounded regardless of
    // how many frames the source has.
    let budget_side = ((GIF_PIXEL_BUDGET / frames.len() as u64) as f64).sqrt() as u32;
    let out = out_px.min(budget_side).max(GIF_MIN_SIDE);
    let out_u16 = out as u16;

    // Palette quantization (NeuQuant) is the hot cost and is independent across frames, so crop +
    // resize + quantize every frame IN PARALLEL across the machine's cores, then write them (LZW-
    // compressing as it goes) in source order. NeuQuant can't be parallelized within one frame, but
    // across frames it can, so the re-encode's wall-clock is ~= one core's work / core count. The
    // caller runs this off the UI thread; the parallelism keeps it short.
    let items: Vec<_> = frames.into_iter().enumerate().collect();
    let n = items.len();
    let workers = std::thread::available_parallelism()
        .map_or(1, |p| p.get())
        .clamp(1, n);
    let mut encoded: Vec<Option<gif::Frame<'static>>> = (0..n).map(|_| None).collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(n.div_ceil(workers))
            .map(|batch| {
                scope.spawn(move || {
                    batch
                        .iter()
                        .map(|(idx, frame)| {
                            (*idx, quantize_frame(frame, sx, sy, side, out, out_u16))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for handle in handles {
            if let Ok(batch) = handle.join() {
                for (idx, gframe) in batch {
                    encoded[idx] = Some(gframe);
                }
            }
        }
    });
    // A worker that panicked leaves its slots empty; never emit a partial GIF.
    if encoded.iter().any(Option::is_none) {
        return None;
    }

    let tmp = temp_gif_path();
    let mut encoder = gif::Encoder::new(File::create(&tmp).ok()?, out_u16, out_u16, &[]).ok()?;
    // Always loop: the cover plays only while hovered, so a play-once source that froze mid-hover
    // would read as broken. Looping-while-hovered is the hover-to-play contract, so we ignore the
    // source's loop count by design.
    encoder.set_repeat(gif::Repeat::Infinite).ok()?;
    for gframe in encoded.into_iter().flatten() {
        encoder.write_frame(&gframe).ok()?;
    }
    Some(tmp)
}

/// Crop + resize one decoded frame to the `out`-pixel square, then quantize it to a 256-colour
/// palette (NeuQuant). The quantization is the hot, per-frame-independent cost, so the caller runs
/// this across frames in parallel; the much cheaper LZW compression happens in the sequential
/// `write_frame`. Delay is carried over (GIF stores it in centiseconds; a zero delay becomes 1 cs
/// so players do not race through the frames).
fn quantize_frame(
    frame: &image::Frame,
    sx: u32,
    sy: u32,
    side: u32,
    out: u32,
    out_u16: u16,
) -> gif::Frame<'static> {
    let delay_cs = (std::time::Duration::from(frame.delay()).as_millis() as u64 / 10).max(1) as u16;
    let cropped = image::imageops::crop_imm(frame.buffer(), sx, sy, side, side).to_image();
    let resized =
        image::imageops::resize(&cropped, out, out, image::imageops::FilterType::Lanczos3);
    let mut rgba = resized.into_raw();
    let mut gframe = gif::Frame::from_rgba_speed(out_u16, out_u16, &mut rgba, GIF_ENCODE_SPEED);
    gframe.delay = delay_cs;
    gframe
}

/// Whether `path` is an animated GIF (more than one frame). Used to gate hover playback so a
/// static cover (a JPEG/PNG, or a single-frame GIF) never requests the animating load nor keeps
/// the frame loop awake. Decodes at most two frames; `false` for a non-GIF or any read/decode
/// error. Callers cache the result per path (see `MediaCache::path_is_animated`).
pub(crate) fn is_animated_gif(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(decoder) = GifDecoder::new(BufReader::new(file)) else {
        return false;
    };
    let mut frames = decoder.into_frames();
    // A first frame alone is a still; a second frame means it animates.
    frames.next().is_some() && frames.next().is_some()
}

/// A process-unique temp `.gif` path (pid + monotonic counter), mirroring the
/// PNG crop export's temp naming.
fn temp_gif_path() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("soul-cover-crop-{pid}-{n}.gif"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
    use image::{AnimationDecoder, Delay, Frame, RgbaImage};
    use std::fs::File;
    use std::io::BufReader;

    fn write_two_frame_gif(w: u32, h: u32) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("soul-gif-src-{}.gif", std::process::id()));
        let file = File::create(&path).expect("create src gif");
        let mut enc = GifEncoder::new(file);
        enc.set_repeat(Repeat::Infinite).expect("repeat");
        let red = RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]));
        let blue = RgbaImage::from_pixel(w, h, image::Rgba([30, 30, 200, 255]));
        enc.encode_frame(Frame::from_parts(
            red,
            0,
            0,
            Delay::from_numer_denom_ms(100, 1),
        ))
        .expect("f0");
        enc.encode_frame(Frame::from_parts(
            blue,
            0,
            0,
            Delay::from_numer_denom_ms(200, 1),
        ))
        .expect("f1");
        drop(enc);
        path
    }

    #[test]
    fn crop_gif_preserves_frames_delays_and_squares_them() {
        let src = write_two_frame_gif(400, 300);
        let out = crop_gif_to_temp(&src, 50, 20, 240, 1024)
            .expect("the gif crop pipeline decodes, crops, resizes and re-encodes");
        assert_eq!(out.extension().unwrap(), "gif");

        let decoder = GifDecoder::new(BufReader::new(File::open(&out).unwrap())).unwrap();
        let frames = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(), 2, "all frames survive the re-encode");
        for f in &frames {
            assert_eq!((f.buffer().width(), f.buffer().height()), (1024, 1024));
        }
        assert_eq!(
            frames[0].delay().numer_denom_ms(),
            (100, 1),
            "frame 0 delay kept"
        );
        assert_eq!(
            frames[1].delay().numer_denom_ms(),
            (200, 1),
            "frame 1 delay kept"
        );

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&out);
    }

    fn write_n_frame_gif(w: u32, h: u32, n: u32) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("soul-gif-src-n-{}.gif", std::process::id()));
        let file = File::create(&path).expect("create src gif");
        let mut enc = GifEncoder::new_with_speed(file, 30);
        enc.set_repeat(Repeat::Infinite).expect("repeat");
        for i in 0..n {
            let c = (i % 256) as u8;
            let img = RgbaImage::from_pixel(w, h, image::Rgba([c, 30, 200, 255]));
            enc.encode_frame(Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            ))
            .expect("frame");
        }
        drop(enc);
        path
    }

    /// A many-frame GIF must not re-encode at the full requested size: the per-frame side is
    /// shrunk so `frames * side^2` stays within the budget, keeping the synchronous re-encode
    /// bounded. Regression for the cover-crop UI hang (a short cover GIF pinned a core for minutes
    /// at 1024 px and the slowest palette quantization).
    #[test]
    fn crop_gif_bounds_the_output_for_a_many_frame_gif() {
        let frames = 160u32;
        let src = write_n_frame_gif(64, 64, frames);
        let out = crop_gif_to_temp(&src, 0, 0, 64, 512)
            .expect("the gif crop pipeline handles a many-frame gif");

        let decoder = GifDecoder::new(BufReader::new(File::open(&out).unwrap())).unwrap();
        let decoded = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(
            decoded.len() as u32,
            frames,
            "every frame survives the re-encode"
        );
        let side = decoded[0].buffer().width();
        assert!(
            side < 512,
            "a {frames}-frame gif must shrink below the requested 512 px to stay in budget (got {side})"
        );
        assert!(side >= 64, "but never below the 64 px floor (got {side})");
        assert_eq!(
            (decoded[0].buffer().width(), decoded[0].buffer().height()),
            (side, side),
            "frames stay square"
        );

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&out);
    }
}
