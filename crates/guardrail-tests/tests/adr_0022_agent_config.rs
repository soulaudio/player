//! ADR 0022: agent config lives in the repo (docs/guardrails/agent-config.md).

mod common;

use common::{read, root};

#[test]
fn adr_0022_claude_md_routes_to_agents_md() {
    assert_eq!(
        read("0022", "CLAUDE.md").trim(),
        "@AGENTS.md",
        "ADR 0022: CLAUDE.md must be exactly `@AGENTS.md`"
    );
    let agents = read("0022", "AGENTS.md");
    assert!(
        agents.contains("docs/guardrails/") && agents.contains("docs/adr/"),
        "ADR 0022: AGENTS.md must route to docs/guardrails/ and docs/adr/"
    );
}

#[test]
fn adr_0022_settings_enable_only_lsp_plugins() {
    let settings: serde_json::Value = serde_json::from_str(&read("0022", ".claude/settings.json"))
        .expect("ADR 0022: settings.json is JSON");
    let obj = settings
        .as_object()
        .expect("ADR 0022: settings.json is an object");
    let extra: Vec<&String> = obj
        .keys()
        .filter(|k| !["hooks", "enabledPlugins", "env"].contains(&k.as_str()))
        .collect();
    assert!(
        extra.is_empty(),
        "ADR 0022: settings.json may hold only hooks, enabledPlugins, env; found {extra:?}"
    );
    let plugins = obj["enabledPlugins"]
        .as_object()
        .expect("ADR 0022: enabledPlugins is set");
    let bad: Vec<&String> = plugins
        .keys()
        .filter(|k| !k.ends_with("-lsp@claude-plugins-official"))
        .collect();
    assert!(
        bad.is_empty(),
        "ADR 0022: only *-lsp@claude-plugins-official plugins, found {bad:?}"
    );
    assert_eq!(
        plugins.get("rust-analyzer-lsp@claude-plugins-official"),
        Some(&serde_json::Value::Bool(true)),
        "ADR 0022: rust-analyzer-lsp must be enabled"
    );
    let gitignore = read("0022", ".gitignore");
    let lines: Vec<&str> = gitignore.lines().map(str::trim).collect();
    assert!(
        lines.contains(&"/.claude/settings.local.json")
            && !lines
                .iter()
                .any(|l| matches!(*l, "/.claude/" | ".claude/" | "/.claude" | ".claude")),
        "ADR 0022: .gitignore must ignore /.claude/settings.local.json, not the whole .claude/"
    );
}

#[test]
fn adr_0022_the_vendored_checker_runs_in_hooks_and_ci() {
    let checker = "scripts/guardrails/agent-config-check.py";
    assert!(
        root().join(checker).is_file(),
        "ADR 0022: {checker} is missing"
    );
    assert!(
        root().join(".claude/requires.yaml").is_file(),
        "ADR 0022: .claude/requires.yaml is missing"
    );
    for f in ["lefthook.yml", ".github/workflows/ci-guardrails.yml"] {
        assert!(
            read("0022", f).contains(checker),
            "ADR 0022: {f} must run {checker}"
        );
    }
}
