import { logout } from "./auth";

export default function App() {
  return (
    <main className="flex min-h-full items-center justify-center p-8">
      <section className="w-full max-w-md rounded-2xl border border-border bg-card p-8 text-center">
        <h1 className="text-xl font-semibold text-fg">soul-server admin</h1>
        <p className="mt-2 text-sm text-text-secondary">
          You are signed in. The dashboard and management tools arrive in the
          next slice.
        </p>
        <button
          type="button"
          onClick={logout}
          className="mt-6 rounded-lg border border-border px-4 py-2 text-sm font-medium text-fg hover:bg-muted"
        >
          Sign out
        </button>
      </section>
    </main>
  );
}
