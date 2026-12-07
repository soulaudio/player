// The landing page of the admin shell: server status, live /v0 metrics, and
// a Rescan action. Reads the existing `status` command (requires
// library:manage, which is why the nav only shows this page to a token that
// holds it); the server still enforces that independently of the UI gate.
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ApiError, AuthRequiredError, apiCommand } from "../api";
import type { CommandOutput } from "../types";

type StatusOutput = Extract<CommandOutput, { output: "status" }>;
type RescannedOutput = Extract<CommandOutput, { output: "rescanned" }>;

function formatUptime(totalSeconds: number): string {
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = Math.floor(totalSeconds % 60);
  const parts: string[] = [];
  if (hours > 0) {
    parts.push(`${hours}h`);
  }
  if (hours > 0 || minutes > 0) {
    parts.push(`${minutes}m`);
  }
  parts.push(`${seconds}s`);
  return parts.join(" ");
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes;
  let unitIndex = -1;
  do {
    value /= 1024;
    unitIndex += 1;
  } while (value >= 1024 && unitIndex < units.length - 1);
  return `${value.toFixed(value >= 10 ? 0 : 1)} ${units[unitIndex]}`;
}

function describeError(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

interface StatCardProps {
  label: string;
  value: ReactNode;
}

function StatCard({ label, value }: StatCardProps) {
  return (
    <div className="rounded-2xl border border-border bg-card p-5">
      <p className="text-xs font-medium uppercase tracking-[0.12em] text-text-secondary">
        {label}
      </p>
      <p className="mt-2 font-mono text-2xl tabular-nums text-fg">{value}</p>
    </div>
  );
}

export default function Dashboard() {
  const [status, setStatus] = useState<StatusOutput | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [rescanning, setRescanning] = useState(false);
  const [rescanNote, setRescanNote] = useState<string | null>(null);

  const fetchStatus = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await apiCommand<StatusOutput>({ command: "status" });
      setStatus(result);
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        // The auth store already flipped isAuthed to false on this same
        // throw; RequireAuth redirects to /login on its next render.
        return;
      }
      setError(describeError(err, "Could not load server status. Try again."));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    fetchStatus();
  }, [fetchStatus]);

  async function handleRescan() {
    setRescanning(true);
    setRescanNote(null);
    setError(null);
    try {
      const result = await apiCommand<RescannedOutput>({ command: "rescan" });
      setRescanNote(`Rescanned. Library is now at index v${result.index_version}.`);
      await fetchStatus();
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        return;
      }
      setError(describeError(err, "Could not rescan the library. Try again."));
    } finally {
      setRescanning(false);
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <div>
        <h1 className="text-xl font-semibold text-fg">Dashboard</h1>
        <p className="mt-1 text-sm text-text-secondary">
          Server status and library controls.
        </p>
      </div>

      {loading && (
        <p className="text-sm text-text-secondary">Loading status...</p>
      )}

      {error && (
        <div
          role="alert"
          className="rounded-xl border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}

      {!loading && status && (
        <>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
            <StatCard label="Version" value={status.version} />
            <StatCard label="Users" value={status.user_count} />
            <StatCard
              label="Library roots"
              value={status.root_count ?? "n/a"}
            />
            {status.metrics && (
              <>
                <StatCard
                  label="Uptime"
                  value={formatUptime(status.metrics.uptime_secs)}
                />
                <StatCard
                  label="/v0 requests"
                  value={status.metrics.v0_requests}
                />
                <StatCard
                  label="Data served"
                  value={formatBytes(status.metrics.bytes_served)}
                />
              </>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-3 rounded-2xl border border-border bg-card p-5">
            <button
              type="button"
              onClick={handleRescan}
              disabled={rescanning}
              className="rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:opacity-60"
            >
              {rescanning ? "Rescanning..." : "Rescan library"}
            </button>
            <p className="text-sm text-text-secondary">
              Walks the library roots again and rebuilds the index.
            </p>
            {rescanNote && (
              <p className="w-full text-sm text-online">{rescanNote}</p>
            )}
          </div>
        </>
      )}
    </div>
  );
}
