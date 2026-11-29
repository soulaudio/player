//! Architecture test: all image DECODE flows through `app/src/media`. Any `image::`
//! decode entry point, any `jxl_oxide` use, or any `ImageCache` construction OUTSIDE
//! `app/src/media` fails the build, so a second decoder can never reappear. This is the
//! single-implementation rule the media slice exists to enforce.
//!
//! Allowlist (stated so the boundary is auditable):
//!   * `app/src/media/**` itself (the one decoder);
//!   * any line carrying the marker `// arch-allow:` (the crop export encode/dimension
//!     read, the systray one-shot icon, a test that decodes a pipeline's own output);
//!   * whole test-only files (`#![cfg(test)]`): the release benchmarks (`media_bench.rs`)
//!     and this file's own forbidden-token list are fixtures, not a second app decoder;
//!   * `scan_art.rs` TEMPORARILY, until Task 5 deletes it and folds its JXL decode into
//!     `media/decode.rs` (remove the `scan_art.rs` guard then).
//!
//! Test-fixture ENCODERS (`image::RgbImage::new`, `.save(...)`) are not decode entry
//! points and never match the forbidden list.
#![cfg(test)]

/// Decode/construct entry points we forbid outside the media module.
const FORBIDDEN: &[&str] = &[
    "image::open",
    "image::load_from_memory",
    "image::image_dimensions",
    "ImageReader",
    "RgbaImage::from_raw",
    "imageops::thumbnail",
    "jxl_oxide",
    "ImageCache",
];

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
            for pat in FORBIDDEN {
                if code.contains(pat) {
                    offenders.push(format!("  {}:{} -> {}", path.display(), n + 1, pat));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "image decode must live in app/src/media; move these or mark `// arch-allow:`:\n{}",
        offenders.join("\n")
    );
}
