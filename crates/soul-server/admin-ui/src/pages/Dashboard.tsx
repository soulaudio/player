// The landing page of the admin shell. Two groups of numbers: "Usage" (what is
// in the library and what it has served) and "Operations" (how the process is
// running), plus a Rescan action. Reads the `status` command and the
// `/admin/api/library/stats` endpoint, both of which require library:manage
// (which is why the nav only shows this page to a token that holds it; the
// server still enforces that independently of the UI gate).
import { useCallback, useEffect, useState, type ReactNode } from "react";
import {
  ApiError,
  AuthRequiredError,
  apiCommand,
  getLibraryStats,
} from "../api";
import { formatBytes, formatLongDuration } from "../format";
import { useT } from "../i18n";
import type { CommandOutput, LibraryStats } from "../types";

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

function describeError(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

/** A thousands-grouped integer for the viewer's locale. */
function count(n: number): string {
  return n.toLocaleString();
}

function StatCard({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="rounded bg-card p-5">
      <p className="text-xs font-medium uppercase tracking-[0.12em] text-text-secondary">
        {label}
      </p>
      <p className="mt-2 font-mono text-2xl tabular-nums text-fg">{value}</p>
    </div>
  );
}

/** A titled band of stat cards (one of the dashboard's two groups). */
function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold uppercase tracking-[0.12em] text-text-secondary">
        {title}
      </h2>
      <div className="grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-4">
        {children}
      </div>
    </section>
  );
}

export default function Dashboard() {
  const { t } = useT();
  const [status, setStatus] = useState<StatusOutput | null>(null);
  const [stats, setStats] = useState<LibraryStats | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [rescanning, setRescanning] = useState(false);
  const [rescanNote, setRescanNote] = useState<string | null>(null);

  const fetchData = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [statusResult, statsResult] = await Promise.all([
        apiCommand<StatusOutput>({ command: "status" }),
        getLibraryStats(),
      ]);
      setStatus(statusResult);
      setStats(statsResult);
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        // The auth store already flipped isAuthed to false on this same
        // throw; RequireAuth redirects to /login on its next render.
        return;
      }
      setError(describeError(err, t("dashboard.errorLoad")));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    fetchData();
  }, [fetchData]);

  async function handleRescan() {
    setRescanning(true);
    setRescanNote(null);
    setError(null);
    try {
      const result = await apiCommand<RescannedOutput>({ command: "rescan" });
      setRescanNote(
        t("dashboard.rescanned", { version: result.index_version }),
      );
      await fetchData();
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        return;
      }
      setError(describeError(err, t("dashboard.errorRescan")));
    } finally {
      setRescanning(false);
    }
  }

  return (
    <div className="flex flex-col gap-8">
      <div>
        <h1 className="text-xl font-semibold text-fg">
          {t("dashboard.title")}
        </h1>
        <p className="mt-1 text-sm text-text-secondary">
          {t("dashboard.subtitle")}
        </p>
      </div>

      {loading && (
        <p className="text-sm text-text-secondary">{t("dashboard.loading")}</p>
      )}

      {error && (
        <div
          role="alert"
          className="rounded border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}

      {!loading && (status || stats) && (
        <>
          <Section title={t("dashboard.sectionUsage")}>
            {stats && (
              <>
                <StatCard
                  label={t("dashboard.tracks")}
                  value={count(stats.track_count)}
                />
                <StatCard
                  label={t("dashboard.albums")}
                  value={count(stats.album_count)}
                />
                <StatCard
                  label={t("dashboard.artists")}
                  value={count(stats.artist_count)}
                />
                <StatCard
                  label={t("dashboard.genres")}
                  value={count(stats.genre_count)}
                />
                <StatCard
                  label={t("dashboard.libraryTime")}
                  value={formatLongDuration(stats.total_duration_secs)}
                />
              </>
            )}
            {status?.metrics && (
              <>
                <StatCard
                  label={t("dashboard.mediaRequests")}
                  value={count(status.metrics.v0_requests)}
                />
                <StatCard
                  label={t("dashboard.dataServed")}
                  value={formatBytes(status.metrics.bytes_served)}
                />
              </>
            )}
          </Section>

          <Section title={t("dashboard.sectionOperations")}>
            {status?.metrics && (
              <StatCard
                label={t("dashboard.uptime")}
                value={formatUptime(status.metrics.uptime_secs)}
              />
            )}
            {status && (
              <>
                <StatCard
                  label={t("dashboard.serverVersion")}
                  value={status.version}
                />
                <StatCard
                  label={t("dashboard.users")}
                  value={count(status.user_count)}
                />
                <StatCard
                  label={t("dashboard.libraryRoots")}
                  value={
                    status.root_count != null
                      ? count(status.root_count)
                      : t("dashboard.na")
                  }
                />
              </>
            )}
            {stats && (
              <StatCard
                label={t("dashboard.indexVersion")}
                value={count(stats.index_version)}
              />
            )}
          </Section>

          <div className="flex flex-wrap items-center gap-3 border-t border-border pt-5">
            <button
              type="button"
              onClick={handleRescan}
              disabled={rescanning}
              className="rounded bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:opacity-60"
            >
              {rescanning ? t("dashboard.rescanning") : t("dashboard.rescan")}
            </button>
            <p className="text-sm text-text-secondary">
              {t("dashboard.rescanHint")}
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
