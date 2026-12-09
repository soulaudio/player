// The landing page of the admin shell: server status, live /v0 metrics, and
// a Rescan action. Reads the existing `status` command (requires
// library:manage, which is why the nav only shows this page to a token that
// holds it); the server still enforces that independently of the UI gate.
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ApiError, AuthRequiredError, apiCommand } from "../api";
import { formatBytes } from "../format";
import { useT } from "../i18n";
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

function describeError(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

interface StatCardProps {
  label: string;
  value: ReactNode;
}

function StatCard({ label, value }: StatCardProps) {
  return (
    <div className="rounded-lg bg-card p-5">
      <p className="text-xs font-medium uppercase tracking-[0.12em] text-text-secondary">
        {label}
      </p>
      <p className="mt-2 font-mono text-2xl tabular-nums text-fg">{value}</p>
    </div>
  );
}

export default function Dashboard() {
  const { t } = useT();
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
      setError(describeError(err, t("dashboard.errorLoad")));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    fetchStatus();
  }, [fetchStatus]);

  async function handleRescan() {
    setRescanning(true);
    setRescanNote(null);
    setError(null);
    try {
      const result = await apiCommand<RescannedOutput>({ command: "rescan" });
      setRescanNote(
        t("dashboard.rescanned", { version: result.index_version }),
      );
      await fetchStatus();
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
    <div className="flex flex-col gap-6">
      <div>
        <h1 className="text-xl font-semibold text-fg">
          {t("dashboard.title")}
        </h1>
        <p className="mt-1 text-sm text-text-secondary">
          {t("dashboard.subtitle")}
        </p>
      </div>

      {loading && (
        <p className="text-sm text-text-secondary">
          {t("dashboard.loading")}
        </p>
      )}

      {error && (
        <div
          role="alert"
          className="rounded-lg border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}

      {!loading && status && (
        <>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
            <StatCard
              label={t("dashboard.users")}
              value={status.user_count}
            />
            <StatCard
              label={t("dashboard.libraryRoots")}
              value={status.root_count ?? t("dashboard.na")}
            />
            {status.metrics && (
              <>
                <StatCard
                  label={t("dashboard.uptime")}
                  value={formatUptime(status.metrics.uptime_secs)}
                />
                <StatCard
                  label={t("dashboard.v0Requests")}
                  value={status.metrics.v0_requests}
                />
                <StatCard
                  label={t("dashboard.dataServed")}
                  value={formatBytes(status.metrics.bytes_served)}
                />
              </>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-3 rounded-lg bg-card p-5">
            <button
              type="button"
              onClick={handleRescan}
              disabled={rescanning}
              className="rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:opacity-60"
            >
              {rescanning
                ? t("dashboard.rescanning")
                : t("dashboard.rescan")}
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
