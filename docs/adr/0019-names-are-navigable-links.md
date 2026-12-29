# ADR 0019: Artist and album names are navigable links

- Status: Accepted
- Date: 2026-12-12
- Enforced by: `artist_and_album_names_are_navigable_links` in `app/src/arch_tests.rs`

## Context

An artist or album name shown anywhere in the UI should take you to that
artist's or album's detail page, and the link must resolve to a real, populated
page. Historically the album name in a track row (and the album-detail hero
subtitle artist, and the now-playing album line) rendered as plain,
non-navigable text, so the behaviour was inconsistent across surfaces: artists
were links in most places, but albums were never a text link.

## Decision

Artist and album names rendered in the view layer go through the shared link
helpers `views::track_row::link_to_artist` and `views::track_row::link_to_album`
(a `rune::Link` with hover/focus underline, pointer cursor, and an `on_link`
that calls `navigate_to`). A raw `text(<artist/album field>)` in a view is
forbidden. Navigation keys are the display-name string (artist) and an
`AlbumRef` carrying the durable uid (album), so a link resolves to the same
bucket `group_artists` / `group_albums` produce (never a dead end).

Deliberate non-links carry an auditable `// arch-allow:` marker: an empty artist
(no page to open), and the two Settings surfaces that are not browse targets
(the theme-preview sample track, and the missing-files group whose tracks are
gone). Detail-hero titles stay plain: they name the page you are already on.

## Enforcement

`app/src/arch_tests.rs::artist_and_album_names_are_navigable_links` walks
`app/src/views/**` and fails the build on a plain-text name render
(`text(artist`, `text(album`, ...) that is not wrapped in a link helper and not
`// arch-allow:`-marked. Runtime `Runtime<State>` tests click each link and
assert it lands on a populated detail page. The walker is a textual guard (like
the sibling arch tests); the review gate and the runtime tests are the backstops.

## Consequences

New name renders must use the helpers. A genuinely non-navigable name is a
one-line documented exception rather than a silent plain-text render.
