// Wire types mirroring the soul-server admin HTTP contract. Keep these in
// lockstep with the backend handlers in crates/soul-server/src/proto/native.rs.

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
  | { output: "done" };
