//! Architecture test: image DECODE is meant to flow through `app/src/media`. This source-walking
//! `#[test]` catches the direct and accidental ways a second decoder creeps back in: an `image::`
//! decode entry point, a `jxl_oxide` use, a `rune::ImageCache` construction, or an aliased / glob
//! `use image` / `use jxl_oxide` import (which would let a renamed `img::open` dodge the literal
//! `image::` check) anywhere OUTSIDE `app/src/media`. It is a textual guard, not a full
//! symbol-resolution pass: a determined author could still reach a decoder through fully dynamic
//! dispatch, so the human review gate remains the backstop. In practice it makes the single-
//! implementation rule hard to break by accident and loud to break on purpose.
//!
//! Allowlist (stated so the boundary is auditable):
//!   * `app/src/media/**` itself (the one decoder);
//!   * any line carrying the marker `// arch-allow:` (the crop export encode/dimension read, the
//!     systray one-shot icon, a test that decodes a pipeline's own output);
//!   * whole test-only files (`#![cfg(test)]`): the release benchmarks (`media_bench.rs`) and this
//!     file's own forbidden-token list are fixtures, not a second app decoder;
//!   * `scan_art.rs` TEMPORARILY, until Task 5 deletes it and folds its JXL decode into
//!     `media/decode.rs` (remove the `scan_art.rs` guard then).
//!
//! Test-fixture ENCODERS (`image::RgbImage::new`, `.save(...)`) are not decode entry points and
//! never match the forbidden list.
#![cfg(test)]

/// Decode/construct entry points, and the aliasable crate imports, we forbid outside the media
/// module. The `use image::` / `use image as` entries close the rename-the-crate evasion: an
/// `use image as img; img::open(..)` has no `image::` literal at the call site, so we flag the
/// import instead.
const FORBIDDEN: &[&str] = &[
    "image::open",
    "image::load_from_memory",
    "image::image_dimensions",
    "ImageReader",
    "RgbaImage::from_raw",
    "imageops::thumbnail",
    "jxl_oxide",
    "ImageCache",
    // Aliasable crate imports: catch `use image as img;` / `use image::{..}` / `use image::X as Y`
    // so a renamed decoder (`img::open(..)`) cannot slip past the literal `image::` checks above.
    "use image as",
    "use image::",
];

/// The first forbidden token appearing in `code` (a source line with any trailing `//` comment
/// already stripped), or `None`. Exposed so a unit test can pin the matching rules.
fn offending_token(code: &str) -> Option<&'static str> {
    FORBIDDEN.iter().copied().find(|pat| code.contains(pat))
}

fn rust_sources(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, String)>) {
    for entry in std::fs::read_dir(dir)
        .expect("read the source dir")
        .flatten()
    {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push((
                path.clone(),
                std::fs::read_to_string(&path).expect("read a source file"),
            ));
        }
    }
}

#[test]
fn image_decode_is_confined_to_the_media_module() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let media = src.join("media");
    let mut files = Vec::new();
    rust_sources(&src, &mut files);

    let mut offenders = Vec::new();
    for (path, text) in &files {
        if path.starts_with(&media) {
            continue; // the module itself is the one allowed decoder
        }
        if path.ends_with("scan_art.rs") {
            continue; // arch-allow: until Task 5 migration deletes scan_art.rs
        }
        // A test-only file (`#![cfg(test)]`) holds fixtures and benchmarks, not a second app
        // decoder: the release benches decode fixtures, and this very file lists the forbidden
        // tokens as strings. Skip those wholesale (an inline test decode in a non-test file
        // still needs an explicit `// arch-allow:`).
        if text
            .lines()
            .any(|l| l.trim_start().starts_with("#![cfg(test)]"))
        {
            continue;
        }
        for (n, line) in text.lines().enumerate() {
            if line.contains("//") && line.contains("arch-allow:") {
                continue; // explicitly allowlisted (crop encode/save, systray icon, test output)
            }
            // Ignore doc/line comments that merely mention a token.
            let code = line.split("//").next().unwrap_or(line);
            if let Some(pat) = offending_token(code) {
                offenders.push(format!("  {}:{} -> {}", path.display(), n + 1, pat));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "image decode must live in app/src/media; move these or mark `// arch-allow:`:\n{}",
        offenders.join("\n")
    );
}

/// The matcher flags the direct call AND the aliased / glob import evasions, without false
/// positives on unrelated identifiers or the host's own `ImageFormat` enum.
#[test]
fn the_walker_flags_aliased_and_glob_image_imports() {
    assert!(offending_token("let i = image::open(p);").is_some());
    assert!(
        offending_token("use image as img;").is_some(),
        "an aliased crate import (`use image as img;`) lets `img::open` dodge the literal check"
    );
    assert!(offending_token("use image::{open, load_from_memory};").is_some());
    assert!(offending_token("use image::open as decode_it;").is_some());
    assert!(offending_token("use jxl_oxide::JxlImage;").is_some());
    // No false positives.
    assert!(offending_token("let n = images.len();").is_none());
    assert!(offending_token("use soul_player_host::ImageFormat;").is_none());
}
