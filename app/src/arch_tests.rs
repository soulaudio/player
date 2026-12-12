//! Architecture test: image DECODE is meant to flow through `app/src/media`. This source-walking
//! `#[test]` catches the direct and accidental ways a second decoder creeps back in: an `image::`
//! decode entry point, a `jxl` / `jxl_image_rs_integration` use, a `rune::ImageCache` construction,
//! or an aliased / glob `use image` / `use jxl` import (which would let a renamed `img::open` dodge
//! the literal `image::` check) anywhere OUTSIDE `app/src/media`. It is a textual guard, not a full
//! symbol-resolution pass: a determined author could still reach a decoder through fully dynamic
//! dispatch, so the human review gate remains the backstop. In practice it makes the single-
//! implementation rule hard to break by accident and loud to break on purpose.
//!
//! Allowlist (stated so the boundary is auditable):
//!   * `app/src/media/**` itself (the one decoder);
//!   * any line carrying the marker `// arch-allow:` (the crop export encode/dimension read, the
//!     systray one-shot icon, a test that decodes a pipeline's own output);
//!   * whole test-only files (`#![cfg(test)]`): the release benchmarks (`perf/decode.rs` and the
//!     rest of `perf/*.rs`) and this file's own forbidden-token list are fixtures, not a second
//!     app decoder.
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
    // The JPEG XL decoder (`jxl` crate, driven via `jxl::api::...`) and its `image`-crate shim
    // (`jxl_image_rs_integration`). `jxl::` is specific enough not to touch the host's own
    // `ImageFormat::Jxl` (capital `J`) or `*.jxl` path literals in tests elsewhere.
    "jxl::",
    "jxl_image_rs_integration",
    "ImageCache",
    // Aliasable crate imports: catch `use image as img;` / `use image::{..}` / `use image::X as Y`
    // so a renamed decoder (`img::open(..)`) cannot slip past the literal `image::` checks above.
    "use image as",
    "use image::",
    // The same evasion for the jxl crate: `use jxl as j;` has no `jxl::` literal at the call site.
    "use jxl as",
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
        "[ADR 0003: docs/adr/0003-one-image-decoder-in-media.md] image decode must live in \
         app/src/media; move these or mark `// arch-allow:`:\n{}",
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
    assert!(offending_token("use jxl::api::JxlDecoder;").is_some());
    assert!(
        offending_token("use jxl as j;").is_some(),
        "an aliased jxl import (`use jxl as j;`) lets `j::api::...` dodge the literal `jxl::` check"
    );
    assert!(offending_token("let d = jxl_image_rs_integration::JxlDecoder::new(r);").is_some());
    // No false positives.
    assert!(offending_token("let n = images.len();").is_none());
    assert!(offending_token("use soul_player_host::ImageFormat;").is_none());
    assert!(
        offending_token("let f = Some(ImageFormat::Jxl);").is_none(),
        "the host's own ImageFormat::Jxl enum variant (capital J) is not a decoder use"
    );
    assert!(
        offending_token(r#"put(&root, "Album/obi.jxl", bytes);"#).is_none(),
        "a *.jxl path literal in a test fixture is not a decoder use"
    );
}

// ============================================================================================
// RULE: no blocking media/file I/O on the UI thread, in the VIEW layer (`app/src/views/**`).
//
// The nav-latency fix (nav-instant-report / nav-latency-report F1) moved every cover byte/tag
// read off the UI thread into `app/src/media` (which schedules decodes on worker threads). A
// `view()` render builds the whole tree every commit (a playback tick re-runs it ~8x/s), per
// visible tile; a single blocking `host.art(id)` (opens the audio file + extracts the embedded
// PICTURE block), `host.side_bytes`/`side_thumb`, a raw file read/stat on a media path, a tag
// parse, or the synchronous `media.has_art(..)` art probe inside `view()` stalls first paint by
// up to two full embedded-cover reads PER TILE (~30-40 USB-drive reads on a first nav frame).
//
// This source-walking `#[test]` FAILS the build if any file in the view layer references one of
// those blocking primitives directly. Media/texture requests must route through
// `crate::media::MediaCache` (`image` / `scan_image`), which returns the best cached tier
// instantly and resolves the rest async on the pool.
//
// Allowlist (so the boundary is auditable):
//   * `app/src/media/**` is NOT scanned (it is the one place that fetches bytes, on workers);
//   * `#[cfg(test)]` / `#[test]` items and whole `#![cfg(test)]` files (fixtures legitimately
//     call `host.art` / read files to build inputs and assert on them);
//   * any line carrying the marker `// arch-allow:` (an audited non-UI-thread use).
//
// It is a textual guard, not a symbol-resolution pass (the human review gate remains the
// backstop); in practice it makes the "no blocking media/file I/O in a view" rule hard to break
// by accident and loud to break on purpose.
// ============================================================================================

/// Blocking media/file-I/O entry points forbidden in the view layer. Each represents a UI-thread
/// stall a `view()` render would pay per visible tile; the fix routes them through `crate::media`.
const FORBIDDEN_VIEW_IO: &[&str] = &[
    // The expensive host cover/scan byte fetches (open file + extract/transcode): decode input,
    // already worker territory inside `crate::media`.
    "host.art(",
    "host.side_bytes(",
    "host.side_thumb(",
    // The synchronous art-presence probe through the cache (today a full `host.art` read to get a
    // bool). Folded into `media::image` so a view no longer gates a tile on a blocking tag read.
    ".has_art(",
    // Direct file reads / stats on the render path (a cover path, a media file). `fs::read(` does
    // not match `fs::read_to_string(` / `fs::read_dir(`; a legitimate non-media read is rare in a
    // view and takes an explicit `// arch-allow:`.
    "File::open(",
    "fs::read(",
    "fs::metadata(",
    ".is_file(",
    // A tag read on the UI thread (cover bytes, metadata): belongs behind the async module.
    "soul_audio_tags",
];

/// The first forbidden view-I/O token in `code` (a source line with any trailing `//` comment
/// already stripped), or `None`. Exposed so a unit test can pin the matching rules.
fn offending_view_io(code: &str) -> Option<&'static str> {
    FORBIDDEN_VIEW_IO
        .iter()
        .copied()
        .find(|pat| code.contains(pat))
}

/// 0-based line indices that fall inside a `#[cfg(test)]` / `#[test]` item, found by brace
/// matching from the attribute's opening brace to its close. Lets the view walker honor the
/// `#[cfg(test)]` allowance (test fixtures legitimately call `host.art` / read files) without a
/// full parser. Brace-counting is a heuristic (like the rest of this guard); an edge case takes
/// a `// arch-allow:`.
fn test_region_lines(text: &str) -> std::collections::HashSet<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let mut test = std::collections::HashSet::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[test]") {
            let mut depth: i32 = 0;
            let mut opened = false;
            let mut j = i;
            while j < lines.len() {
                for ch in lines[j].chars() {
                    match ch {
                        '{' => {
                            depth += 1;
                            opened = true;
                        }
                        '}' => depth -= 1,
                        _ => {}
                    }
                }
                test.insert(j);
                if opened && depth <= 0 {
                    break;
                }
                j += 1;
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    test
}

#[test]
fn no_blocking_media_or_file_io_on_the_ui_thread_in_views() {
    let views = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("views");
    let mut files = Vec::new();
    rust_sources(&views, &mut files);

    let mut offenders = Vec::new();
    for (path, text) in &files {
        // A whole test-only file is fixtures, not a view render path.
        if text
            .lines()
            .any(|l| l.trim_start().starts_with("#![cfg(test)]"))
        {
            continue;
        }
        let test_lines = test_region_lines(text);
        for (n, line) in text.lines().enumerate() {
            if test_lines.contains(&n) {
                continue; // a `#[cfg(test)]` / `#[test]` item: fixtures may read files / tags
            }
            if line.contains("//") && line.contains("arch-allow:") {
                continue; // an audited non-UI-thread use
            }
            // Ignore doc/line comments that merely mention a token.
            let code = line.split("//").next().unwrap_or(line);
            if let Some(pat) = offending_view_io(code) {
                offenders.push(format!("  {}:{} -> {}", path.display(), n + 1, pat));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0004: docs/adr/0004-no-blocking-io-in-views.md] no blocking media/file I/O belongs \
         on the UI thread in a view; route these through crate::media (image/scan_image) or mark \
         `// arch-allow:`:\n{}",
        offenders.join("\n")
    );
}

/// Whether `code` paints a GPU image surface directly (`pixels_fit` / `surface`). Every cover /
/// artwork MUST render through the ONE shared component, `views::player::image_el`, so the whole
/// app gets the same progressive load (ThumbHash blur backing + the decoded tier dissolving in,
/// never the bare background) and the same caching, rather than each surface re-deriving it. A
/// genuinely non-cover surface (the decorative grain, the scans gallery's own path, the live crop
/// preview) opts out with an audited `// arch-allow:` on the line.
fn offending_media_render(code: &str) -> Option<&'static str> {
    [".pixels_fit(", ".surface("]
        .into_iter()
        .find(|pat| code.contains(pat))
}

/// Every cover/artwork paint flows through the single shared media component (`image_el`), so the
/// progressive load + caching are universal and enforced: a new direct `pixels_fit` in a view must
/// either route through `image_el` or carry an audited `// arch-allow:` (the non-cover exceptions).
#[test]
fn all_cover_rendering_goes_through_the_shared_media_component() {
    let views = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("views");
    let mut files = Vec::new();
    rust_sources(&views, &mut files);

    let mut offenders = Vec::new();
    for (path, text) in &files {
        if text
            .lines()
            .any(|l| l.trim_start().starts_with("#![cfg(test)]"))
        {
            continue;
        }
        let test_lines = test_region_lines(text);
        for (n, line) in text.lines().enumerate() {
            if test_lines.contains(&n) {
                continue;
            }
            if line.contains("//") && line.contains("arch-allow:") {
                continue;
            }
            let code = line.split("//").next().unwrap_or(line);
            if let Some(pat) = offending_media_render(code) {
                offenders.push(format!("  {}:{} -> {}", path.display(), n + 1, pat));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0005: docs/adr/0005-covers-render-through-image-el.md] cover/artwork must render \
         through the shared `views::player::image_el` component (one progressive-load + caching \
         path for the whole app), not a direct `pixels_fit`; route it through `image_el` or add an \
         audited `// arch-allow:`:\n{}",
        offenders.join("\n")
    );
}

/// The media-render matcher flags a direct surface paint, not an unrelated call.
#[test]
fn the_media_render_walker_flags_direct_surface_paints() {
    assert!(offending_media_render("base.pixels_fit(img.pixels(), fit)").is_some());
    assert!(offending_media_render("el().surface(native, fit)").is_some());
    assert!(offending_media_render("image_el(frame, size, corner, p, fit)").is_none());
    assert!(offending_media_render("let n = tracks.len();").is_none());
}

/// The view-I/O matcher flags each blocking primitive and the synchronous art probe, without
/// false positives on the async module entry points a view SHOULD use.
#[test]
fn the_view_io_walker_flags_blocking_media_and_file_calls() {
    assert!(
        offending_view_io("if s.media.has_art(&s.host, id) {").is_some(),
        "the synchronous has_art probe is a blocking tag read on the UI thread"
    );
    assert!(offending_view_io("let c = s.host.art(id);").is_some());
    assert!(offending_view_io("host.side_thumb(album, index, px)").is_some());
    assert!(offending_view_io("host.side_bytes(album, index)").is_some());
    assert!(offending_view_io("let f = std::fs::File::open(p)?;").is_some());
    assert!(offending_view_io("let b = std::fs::read(path)?;").is_some());
    assert!(offending_view_io("if p.is_file() {").is_some());
    assert!(offending_view_io("let m = std::fs::metadata(path)?;").is_some());
    assert!(offending_view_io("use soul_audio_tags::read;").is_some());
    // No false positives: the ASYNC module entry points a view is meant to call, and unrelated
    // file helpers that are not raw media reads.
    assert!(
        offending_view_io("let frame = s.media.image(key, &s.host, app, want);").is_none(),
        "routing through the async media module is the correct pattern, not a violation"
    );
    assert!(
        offending_view_io("let _ = s.media.scan_image(item, album, &s.host, app, want);").is_none()
    );
    assert!(offending_view_io("let s = std::fs::read_to_string(path)?;").is_none());
    assert!(offending_view_io("for e in std::fs::read_dir(dir)? {").is_none());
    assert!(offending_view_io("let n = tracks.len();").is_none());
}

/// Raw artist/album NAME renders forbidden in a view: a `text(<name field>)` not routed
/// through the shared link helpers. A new page that prints an artist or album name as plain,
/// non-navigable text trips this. A textual guard (like the sibling walkers): the link-wrapped
/// cells funnel through `link_to_artist` / `link_to_album`, and the genuine non-links carry an
/// audited `// arch-allow:`.
const FORBIDDEN_NAME_TEXT: &[&str] = &[
    "text(artist",
    "text(album",
    "text(t.artist",
    "text(t.album",
    "text(&artist",
    "text(&album",
];

/// The first forbidden raw-name token in `code` (a source line with any trailing `//` comment
/// already stripped), or `None`. Exposed so a unit test can pin the matching rules.
fn offending_name_text(code: &str) -> Option<&'static str> {
    FORBIDDEN_NAME_TEXT
        .iter()
        .copied()
        .find(|pat| code.contains(pat))
}

#[test]
fn artist_and_album_names_are_navigable_links() {
    let views = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("views");
    let mut files = Vec::new();
    rust_sources(&views, &mut files);

    let mut offenders = Vec::new();
    for (path, text) in &files {
        if text
            .lines()
            .any(|l| l.trim_start().starts_with("#![cfg(test)]"))
        {
            continue;
        }
        let test_lines = test_region_lines(text);
        let lines: Vec<&str> = text.lines().collect();
        let allow = |l: &str| l.contains("//") && l.contains("arch-allow:");
        for (n, line) in lines.iter().enumerate() {
            if test_lines.contains(&n) {
                continue;
            }
            // An audited non-link: the marker sits on the line or the line directly above it
            // (rustfmt may float a trailing comment up a line in a method chain).
            if allow(line) || n.checked_sub(1).is_some_and(|m| allow(lines[m])) {
                continue;
            }
            let code = line.split("//").next().unwrap_or(line);
            let Some(tok) = offending_name_text(code) else {
                continue;
            };
            // A name cell wrapped in a link helper is correct. rustfmt puts the `link_to_*(`
            // call on the line (or up to two lines) above the inner `text(..)`.
            let wrapped = code.contains("link_to_artist(")
                || code.contains("link_to_album(")
                || (1..=2).any(|back| {
                    n.checked_sub(back).is_some_and(|m| {
                        lines[m].contains("link_to_artist(") || lines[m].contains("link_to_album(")
                    })
                });
            if !wrapped {
                offenders.push(format!("  {}:{} -> {}", path.display(), n + 1, tok));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0019: docs/adr/0019-names-are-navigable-links.md] artist/album names in a view must \
         be navigable links (via views::track_row::link_to_artist / link_to_album), not plain \
         text; route these through a link helper or mark `// arch-allow:` with a reason:\n{}",
        offenders.join("\n")
    );
}

/// The name-text matcher flags a raw artist/album field render, not the link helpers' own
/// neutral `name` binding nor a generic title/subtitle variable.
#[test]
fn the_name_text_walker_flags_plain_names_not_neutral_bindings() {
    assert!(offending_name_text("text(album.to_string())").is_some());
    assert!(offending_name_text("text(artist.clone())").is_some());
    assert!(offending_name_text("text(t.album.as_deref().unwrap_or_default())").is_some());
    // Not a raw name field: the link helpers' own `name` binding, the now-playing album's
    // `aref.name`, and generic title/subtitle variables.
    assert!(offending_name_text("text(name.to_string())").is_none());
    assert!(offending_name_text("text(aref.name.clone())").is_none());
    assert!(offending_name_text("text(title).font(type_::DISPLAY)").is_none());
    assert!(offending_name_text("text(sub)").is_none());
}

/// The brace-balanced body (including the outer `{}`) of the first free fn whose
/// definition starts with `sig`, for scanning one function in isolation. A textual
/// matcher: it assumes the fn has no `{`/`}` inside a string or char literal (true of
/// `handle_key`), so it is a test fixture, not a general parser.
fn fn_body<'a>(src: &'a str, sig: &str) -> &'a str {
    let start = src.find(sig).unwrap_or_else(|| panic!("`{sig}` not found"));
    let open = start + src[start..].find('{').expect("the function has a body");
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    for i in open..bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open..=i];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces in `{sig}`");
}

/// Every key-triggered ACTION in `handle_key` must route through the rebindable shortcut
/// table (`s.shortcuts.action_for` -> `dispatch_shortcut`), so Settings -> Keyboard is the
/// single source of truth for bindings. This flags any `Key::` pattern-match in
/// `handle_key` NOT marked `// arch-allow:` -- the sanctioned non-action exceptions are
/// keybind-capture cancel, modal Escape dismissal, the "/" search focus, and the
/// non-rebindable zoom chords, each carrying the marker with a reason. A new ad-hoc
/// `if key == 'x' { do_thing() }` must instead become a `ShortcutAction`.
#[test]
fn keyboard_actions_route_through_the_shortcut_table() {
    let main = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"),
    )
    .expect("read main.rs");
    let body = fn_body(&main, "fn handle_key(");
    let mut offenders = Vec::new();
    // A `Key::` match is exempt when `// arch-allow: <reason>` sits on its own line OR on the
    // line directly above/below it: rustfmt relocates a comment written after an opening `{`
    // onto the first line INSIDE the block, so a block-explaining marker legitimately lands
    // one line off the match it annotates.
    let lines: Vec<&str> = body.lines().collect();
    for (n, line) in lines.iter().enumerate() {
        let code = line.split("//").next().unwrap_or(line);
        if !code.contains("Key::") {
            continue;
        }
        let adjacent_marked = (n > 0 && lines[n - 1].contains("arch-allow:"))
            || lines.get(n + 1).is_some_and(|l| l.contains("arch-allow:"));
        if !line.contains("arch-allow:") && !adjacent_marked {
            offenders.push(format!("  handle_key +{}: {}", n, line.trim()));
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0006: docs/adr/0006-keyboard-through-shortcut-table.md] keyboard ACTIONS must go \
         through the rebindable shortcut table (register a ShortcutAction in shortcuts.rs), not \
         ad-hoc Key:: handling in handle_key; a genuine non-action exception carries \
         `// arch-allow: <reason>`:\n{}",
        offenders.join("\n")
    );
}

/// Pin `fn_body`: it returns the brace-balanced block and stops at the matching close.
#[test]
fn fn_body_extracts_a_brace_balanced_block() {
    let src = "lead\nfn handle_key(a) -> bool {\n    if a { nest() } else { 0 }\n}\ntrailing {";
    let body = fn_body(src, "fn handle_key(");
    assert!(
        body.starts_with('{') && body.ends_with('}'),
        "body is the braced block"
    );
    assert!(body.contains("nest()"), "includes the inner block");
    assert!(!body.contains("trailing"), "stops at the matching brace");
}

/// Every architecture decision is both RECORDED (a `docs/adr/NNNN-*.md` document, listed in
/// the ADR index) and ENFORCED (cited as `ADR NNNN` by a test's failure message somewhere in
/// the source). This meta-test fails if the two drift apart: a new ADR document with no
/// enforcing test, an ADR cited by a test but never written down, or one missing from the
/// index. It is the guard the ADR README promises, so "each ADR is properly tested" cannot rot.
#[test]
fn architecture_decisions_are_all_recorded() {
    let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = app
        .parent()
        .expect("the app crate has a parent (repo root)");
    let adr_dir = repo.join("docs").join("adr");

    // The ADRs that exist as documents: the `NNNN` prefix of each `NNNN-*.md` (not README).
    let mut documented = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(&adr_dir)
        .expect("read docs/adr")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let prefix = name.split('-').next().unwrap_or("");
        if prefix.len() == 4 && prefix.bytes().all(|b| b.is_ascii_digit()) {
            documented.insert(prefix.to_string());
        }
    }
    assert!(
        !documented.is_empty(),
        "no ADR documents found in {}",
        adr_dir.display()
    );

    // The ADRs cited by an enforcing test: scan the app sources and every workspace crate
    // (host/backend/server src + tests) for a literal `ADR NNNN` tag. The identity (0013-0015),
    // catalog (0016), layering (0017) and AAC (0018) ADRs are enforced by tests outside
    // app/src, so the scan spans all of crates/.
    let mut sources = Vec::new();
    rust_sources(&app.join("src"), &mut sources);
    rust_sources(&repo.join("crates"), &mut sources);
    let all: String = sources.into_iter().map(|(_, t)| t).collect();
    let index = std::fs::read_to_string(adr_dir.join("README.md")).expect("read the ADR index");

    let mut unenforced = Vec::new();
    let mut unindexed = Vec::new();
    for num in &documented {
        if !all.contains(&format!("ADR {num}")) {
            unenforced.push(num.clone());
        }
        if !index.contains(&format!("{num}-")) {
            unindexed.push(num.clone());
        }
    }
    assert!(
        unenforced.is_empty(),
        "every ADR needs an enforcing test that cites it (`ADR NNNN` in a failure message); \
         documented but not enforced anywhere: {unenforced:?}"
    );
    assert!(
        unindexed.is_empty(),
        "every ADR must be listed in docs/adr/README.md; missing from the index: {unindexed:?}"
    );
}

/// [ADR 0016] the catalog is read only through `soul-audio-library`; the raw readers are fenced
/// off in `clippy.toml` (applied by `clippy -D warnings`). This asserts those fences stay present
/// in both the app and the root workspace configs so they cannot be quietly deleted.
#[test]
fn catalog_read_path_is_fenced_in_clippy_config() {
    let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = app
        .parent()
        .expect("the app crate has a parent (repo root)");
    let configs = [app.join("clippy.toml"), repo.join("clippy.toml")];
    let required = [
        "soul_audio_index::IndexReader",
        "soul_audio_repository::CachedSource",
        "soul_audio_multicatalog::MultiCatalog::new",
    ];
    let mut missing: Vec<String> = Vec::new();
    for cfg in &configs {
        let text = std::fs::read_to_string(cfg).unwrap_or_default();
        for pat in &required {
            if !text.contains(pat) {
                missing.push(format!("{} lacks `{pat}`", cfg.display()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "[ADR 0016: docs/adr/0016-one-sanctioned-catalog-read-path.md] clippy.toml must fence the \
         raw catalog readers so catalog access goes through soul-audio-library:\n  {}",
        missing.join("\n  ")
    );
}
