//! The serde wire DTO for lyrics: a serializable mirror of
//! [`soul_audio_lyrics::Lyrics`], which carries no serde derives of its own.
//!
//! This is the JSON contract the remote source server (`GET
//! /v0/track/{id}/lyrics`) answers with and the desktop player's remote source
//! deserializes. It lives in this shared backend crate because both the server
//! and the host assembly depend on it, so the two serialize and parse the
//! identical shape. The conversions are lossless in both directions, so a
//! round-trip reconstructs the exact `Lyrics` the catalog produced (pinned by
//! the round-trip test below).

use serde::{Deserialize, Serialize};
use soul_audio_lyrics::{LyricLine, LyricWord, Lyrics, LyricsKind, LyricsMeta};

/// What timing the lyrics carry (mirrors [`LyricsKind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsKindDto {
    /// No timestamps (a `.txt`, or an untimed `.lrc`/embedded block).
    Plain,
    /// Line-level timestamps.
    LineSynced,
    /// Word-level timestamps (Enhanced-LRC / A2).
    WordSynced,
}

/// A word with its start time (Enhanced-LRC); mirrors [`LyricWord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricWordDto {
    /// Start time of this word in milliseconds.
    pub time_ms: u32,
    /// The word's text.
    pub text: String,
}

/// A single lyric line; mirrors [`LyricLine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLineDto {
    /// Start time in milliseconds, or `None` for a plain/untimed line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u32>,
    /// The line's display text.
    pub text: String,
    /// Word timing for Enhanced-LRC lines; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<LyricWordDto>>,
}

/// LRC metadata tags; mirrors [`LyricsMeta`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricsMetaDto {
    /// The `[ti:]` title tag, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The `[ar:]` artist tag, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// The `[al:]` album tag, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
}

/// A parsed set of lyrics on the wire; mirrors [`Lyrics`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricsDto {
    /// The lyric lines, in the catalog's parsed order.
    pub lines: Vec<LyricLineDto>,
    /// Whether these lyrics are plain, line-synced, or word-synced.
    pub kind: LyricsKindDto,
    /// The `[offset:+/-ms]` tag (milliseconds).
    #[serde(default)]
    pub offset_ms: i32,
    /// The parsed LRC metadata tags.
    #[serde(default)]
    pub meta: LyricsMetaDto,
}

impl From<&Lyrics> for LyricsDto {
    fn from(l: &Lyrics) -> Self {
        LyricsDto {
            lines: l
                .lines
                .iter()
                .map(|line| LyricLineDto {
                    time_ms: line.time_ms,
                    text: line.text.clone(),
                    words: line.words.as_ref().map(|words| {
                        words
                            .iter()
                            .map(|w| LyricWordDto {
                                time_ms: w.time_ms,
                                text: w.text.clone(),
                            })
                            .collect()
                    }),
                })
                .collect(),
            kind: match l.kind {
                LyricsKind::Plain => LyricsKindDto::Plain,
                LyricsKind::LineSynced => LyricsKindDto::LineSynced,
                LyricsKind::WordSynced => LyricsKindDto::WordSynced,
            },
            offset_ms: l.offset_ms,
            meta: LyricsMetaDto {
                title: l.meta.title.clone(),
                artist: l.meta.artist.clone(),
                album: l.meta.album.clone(),
            },
        }
    }
}

impl LyricsDto {
    /// Reconstruct the parsed [`Lyrics`] this DTO was encoded from. Lossless
    /// inverse of [`From<&Lyrics>`](LyricsDto::from).
    #[must_use]
    pub fn into_lyrics(self) -> Lyrics {
        Lyrics {
            lines: self
                .lines
                .into_iter()
                .map(|line| LyricLine {
                    time_ms: line.time_ms,
                    text: line.text,
                    words: line.words.map(|words| {
                        words
                            .into_iter()
                            .map(|w| LyricWord {
                                time_ms: w.time_ms,
                                text: w.text,
                            })
                            .collect()
                    }),
                })
                .collect(),
            kind: match self.kind {
                LyricsKindDto::Plain => LyricsKind::Plain,
                LyricsKindDto::LineSynced => LyricsKind::LineSynced,
                LyricsKindDto::WordSynced => LyricsKind::WordSynced,
            },
            offset_ms: self.offset_ms,
            meta: LyricsMeta {
                title: self.meta.title,
                artist: self.meta.artist,
                album: self.meta.album,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A round-trip (`Lyrics` -> DTO -> JSON -> DTO -> `Lyrics`) reconstructs the
    /// exact original, for a word-synced set carrying an offset and full meta
    /// (the richest shape: line times, per-word times, and tags all survive).
    #[test]
    fn word_synced_lyrics_round_trip_through_json() {
        let original = Lyrics {
            lines: vec![
                LyricLine {
                    time_ms: Some(1000),
                    text: "Hello world".to_string(),
                    words: Some(vec![
                        LyricWord {
                            time_ms: 1000,
                            text: "Hello ".to_string(),
                        },
                        LyricWord {
                            time_ms: 1400,
                            text: "world".to_string(),
                        },
                    ]),
                },
                LyricLine {
                    time_ms: Some(5500),
                    text: "Second line".to_string(),
                    words: None,
                },
            ],
            kind: LyricsKind::WordSynced,
            offset_ms: -250,
            meta: LyricsMeta {
                title: Some("Title".to_string()),
                artist: Some("Artist".to_string()),
                album: Some("Album".to_string()),
            },
        };

        let json = serde_json::to_string(&LyricsDto::from(&original)).expect("encode");
        let decoded: LyricsDto = serde_json::from_str(&json).expect("decode");
        assert_eq!(decoded.into_lyrics(), original);
    }

    /// Plain (untimed) lyrics with empty meta round-trip identically, and the
    /// absent optional fields are simply omitted from the JSON rather than
    /// serialized as nulls.
    #[test]
    fn plain_lyrics_round_trip_and_omit_empty_fields() {
        let original = Lyrics {
            lines: vec![LyricLine {
                time_ms: None,
                text: "No timing here".to_string(),
                words: None,
            }],
            kind: LyricsKind::Plain,
            offset_ms: 0,
            meta: LyricsMeta::default(),
        };

        let json = serde_json::to_string(&LyricsDto::from(&original)).expect("encode");
        assert!(
            !json.contains("null"),
            "absent optional fields are omitted, not serialized as null: {json}"
        );
        let decoded: LyricsDto = serde_json::from_str(&json).expect("decode");
        assert_eq!(decoded.into_lyrics(), original);
    }
}
