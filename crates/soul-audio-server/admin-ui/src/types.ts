// Wire types mirroring the soul-audio-server admin HTTP contract. Keep these in
// lockstep with the backend handlers in crates/soul-audio-server/src/proto/native.rs.

export type Capability =
  | "stream"
  | "library:upload"
  | "library:manage"
  | "users:manage"
  | "*";

export interface TokenPair {
  access_token: string;
  token_type: "Bearer";
  expires_in: number;
  refresh_token: string;
  scope: string;
}

export interface MetricsSnapshot {
  uptime_secs: number;
  v0_requests: number;
  bytes_served: number;
}

// Discriminated on the `output` tag the server stamps on every successful
// POST /admin/api/command response.
export type CommandOutput =
  | {
      output: "status";
      version: string;
      user_count: number;
      root_count: number | null;
      metrics: MetricsSnapshot | null;
    }
  | { output: "rescanned"; index_version: number }
  | { output: "roots"; roots: string[] }
  | {
      output: "users";
      users: { id: number; name: string; caps: Capability[] }[];
    }
  | { output: "user_created"; id: number; name: string; caps: Capability[] }
  | { output: "uploaded"; path: string; index_version: number | null }
  | { output: "removed"; removed: number; index_version: number | null }
  | { output: "done" };

// --- Library browser (GET /admin/api/library/*) ----------------------------
// Mirror the DTOs in crates/soul-audio-server/src/query.rs.

export interface TrackSummary {
  id: number;
  title: string | null;
  artist: string | null;
  album: string | null;
  album_artist: string | null;
  track_no: number;
  disc_no: number;
  duration_secs: number;
  format: string | null;
}

export interface TrackDetail {
  id: number;
  title: string | null;
  artist: string | null;
  album: string | null;
  album_artist: string | null;
  genre: string | null;
  year: number | null;
  track_no: number;
  disc_no: number;
  disc_count: number;
  duration_secs: number;
  format: string | null;
  path: string | null;
  file_size: number | null;
  source_uid: string | null;
  album_uid: number | null;
}

export interface AlbumSummary {
  album_key: number;
  title: string | null;
  album_artist: string | null;
  year: number | null;
  track_count: number;
  has_art: boolean;
  // Durable album address for the cover endpoint (hex source uid). Null on an
  // ephemeral source.
  source_uid: string | null;
  album_uid: number | null;
}

export interface AlbumDetail extends AlbumSummary {
  tracks: TrackSummary[];
}

export interface ArtistSummary {
  name: string;
  track_count: number;
}

export interface SearchResults {
  query: string;
  tracks: TrackSummary[];
  albums: AlbumSummary[];
  artists: ArtistSummary[];
}

export interface LibraryStats {
  track_count: number;
  album_count: number;
  artist_count: number;
  genre_count: number;
  total_duration_secs: number;
  index_version: number;
}

export type FolderKind = "dir" | "file";

export interface FolderEntry {
  name: string;
  path: string;
  kind: FolderKind;
  is_audio: boolean;
  indexed_track_id: number | null;
}
