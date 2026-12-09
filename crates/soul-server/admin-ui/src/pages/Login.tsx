import { useState, type FormEvent } from "react";
import { useNavigate } from "react-router-dom";
import { ApiError } from "../api";
import { login } from "../auth";
import Logo from "../components/Logo";
import { useT } from "../i18n";

export default function Login() {
  const { t } = useT();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const navigate = useNavigate();

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    setPending(true);
    try {
      await login(username, password);
      navigate("/", { replace: true });
    } catch (err) {
      setError(
        err instanceof ApiError ? err.message : t("login.errorGeneric"),
      );
    } finally {
      setPending(false);
    }
  }

  return (
    <main className="flex min-h-full items-center justify-center p-4 sm:p-8">
      <section className="w-full max-w-sm rounded-lg border border-border bg-card p-6 shadow-sm sm:p-8">
        <div className="flex items-center gap-3">
          <Logo className="h-9 w-9 text-primary" />
          <p className="text-lg font-semibold tracking-tight text-fg">
            {t("app.name")}
          </p>
        </div>

        <div className="mt-6 border-t border-border pt-6">
          <h1 className="text-xl font-semibold text-fg">{t("login.title")}</h1>
          <p className="mt-1 text-sm text-text-secondary">
            {t("login.subtitle")}
          </p>
        </div>

        <form className="mt-6 flex flex-col gap-4" onSubmit={handleSubmit}>
          <div className="flex flex-col gap-1.5">
            <label htmlFor="username" className="text-sm font-medium text-fg">
              {t("login.username")}
            </label>
            <input
              id="username"
              name="username"
              type="text"
              autoComplete="username"
              required
              value={username}
              onChange={(event) => setUsername(event.target.value)}
              className="rounded-lg border border-border bg-bg px-3 py-2 text-sm text-fg outline-none placeholder:text-text-secondary focus:border-accent focus:ring-2 focus:ring-accent/40"
              placeholder={t("login.usernamePlaceholder")}
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <label htmlFor="password" className="text-sm font-medium text-fg">
              {t("login.password")}
            </label>
            <input
              id="password"
              name="password"
              type="password"
              autoComplete="current-password"
              required
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              className="rounded-lg border border-border bg-bg px-3 py-2 text-sm text-fg outline-none placeholder:text-text-secondary focus:border-accent focus:ring-2 focus:ring-accent/40"
              placeholder="............"
            />
          </div>

          {error && (
            <p role="alert" className="text-sm text-danger">
              {error}
            </p>
          )}

          <button
            type="submit"
            disabled={pending}
            className="mt-2 rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:opacity-60"
          >
            {pending ? t("login.submitting") : t("login.submit")}
          </button>
        </form>
      </section>
    </main>
  );
}
