//! Frame-preserving crop/re-encode for animated GIF covers. Lives in the media
//! module (the one allowed image decoder) so the arch guard stays satisfied.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::{AnimationDecoder, Frame};

/// Decode every frame of the source GIF (frames are composited to full canvas by
/// the decoder), crop each to the `side`-pixel square at (`sx`, `sy`), resize to
/// `out_px` square, and re-encode a looping animated GIF to a temp file. Returns
/// the temp path, or `None` if the source does not decode as a GIF.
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
    let mut out_frames: Vec<Frame> = Vec::with_capacity(frames.len());
    for frame in frames {
        let delay = frame.delay();
        let buf = frame.into_buffer();
        let cropped = image::imageops::crop_imm(&buf, sx, sy, side, side).to_image();
        let resized = image::imageops::resize(
            &cropped,
            out_px,
            out_px,
            image::imageops::FilterType::Lanczos3,
        );
        out_frames.push(Frame::from_parts(resized, 0, 0, delay));
    }
    let tmp = temp_gif_path();
    let file = File::create(&tmp).ok()?;
    let mut encoder = GifEncoder::new(file);
    // Always loop: the cover plays only while hovered, so a play-once source that froze mid-hover
    // would read as broken. Looping-while-hovered is the hover-to-play contract, so we ignore the
    // source's loop count by design.
    encoder.set_repeat(Repeat::Infinite).ok()?;
    encoder.encode_frames(out_frames).ok()?;
    Some(tmp)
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
}
