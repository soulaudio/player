#!/usr/bin/env python3
"""Check a repo against docs/conventions/agent-config.md (agent config lives in the repo).

  agent-config-check.py [repo-dir]       default: current directory. Exit 1 on any problem.

No third-party modules: requires.yaml is parsed with a tiny reader that understands the documented
shape (top-level keys with inline [a, b] lists or "- item" lists).
"""
import json
import os
import re
import sys

LSP_ALLOWED = re.compile(r"^[a-z0-9-]+-lsp@claude-plugins-official$")
SECRET_VALUE = re.compile(
    r"(gh[pousr]_[A-Za-z0-9]{20,}|glpat-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9_-]{20,}|xox[abp]-[A-Za-z0-9-]{10,}"
    r"|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{10,}|[A-Za-z0-9+/]{40,}={0,2})")
URL_CRED = re.compile(r"https?://[^/\s:@]+:[^/\s@]+@")
VAR = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(:-[^}]*)?\}")


def read_requires(path):
    out, key = {}, None
    for raw in open(path, encoding="utf-8"):
        line = raw.split("#", 1)[0].rstrip()
        if not line.strip():
            continue
        m = re.match(r"^([a-z_]+):\s*(.*)$", line)
        if m:
            key, rest = m.group(1), m.group(2).strip()
            out[key] = [x.strip().strip("'\"") for x in rest.strip("[]").split(",") if x.strip()] if rest.startswith("[") else []
            continue
        m = re.match(r"^\s+-\s+(.+)$", line)
        if m and key:
            out[key].append(m.group(1).strip().strip("'\""))
    return out


def front_matter(path):
    text = open(path, encoding="utf-8").read()
    if not text.startswith("---"):
        return {}
    end = text.find("\n---", 3)
    fm = {}
    for line in text[3:end].splitlines():
        m = re.match(r"^([a-z_-]+):\s*(.*)$", line)
        if m:
            fm[m.group(1)] = m.group(2).strip().strip("'\"")
    return fm


def strings(obj):
    if isinstance(obj, str):
        yield obj
    elif isinstance(obj, dict):
        for v in obj.values():
            yield from strings(v)
    elif isinstance(obj, list):
        for v in obj:
            yield from strings(v)


def check(root):
    p = lambda *a: os.path.join(root, *a)
    errs = []
    # 1. layout
    if not os.path.isfile(p("AGENTS.md")):
        errs.append("AGENTS.md missing")
    if not os.path.isfile(p("CLAUDE.md")) or open(p("CLAUDE.md"), encoding="utf-8").read().strip() != "@AGENTS.md":
        errs.append('CLAUDE.md must be exactly "@AGENTS.md"')
    # 2-3. skills
    skills_dir = p(".claude", "skills")
    if os.path.isdir(skills_dir):
        for name in sorted(os.listdir(skills_dir)):
            d = os.path.join(skills_dir, name)
            if not os.path.isdir(d):
                continue
            sk = os.path.join(d, "SKILL.md")
            if not os.path.isfile(sk):
                errs.append(f"skill {name}: SKILL.md missing")
                continue
            fm = front_matter(sk)
            if fm.get("name") != name:
                errs.append(f"skill {name}: front matter name is {fm.get('name')!r}, must equal the directory")
            if not fm.get("description"):
                errs.append(f"skill {name}: description missing")
            src = os.path.join(d, ".source")
            if os.path.exists(src) and not re.match(r"^datadir/claude-skills@[0-9a-f]{7,40}\s*$", open(src).read()):
                errs.append(f"skill {name}: .source must be 'datadir/claude-skills@<sha>'")
    # 4. mcp + requires
    req = read_requires(p(".claude", "requires.yaml")) if os.path.isfile(p(".claude", "requires.yaml")) else None
    if os.path.isfile(p(".mcp.json")):
        try:
            mcp = json.load(open(p(".mcp.json"), encoding="utf-8"))
        except ValueError as e:
            errs.append(f".mcp.json is not valid JSON: {e}")
            mcp = {}
        servers = mcp.get("mcpServers", {})
        for name, s in servers.items():
            for v in strings(s):
                if "${" in v:
                    continue
                if SECRET_VALUE.search(v) or URL_CRED.search(v):
                    errs.append(f".mcp.json {name}: literal secret-like value (use ${{VAR}})")
            for hk, hv in (s.get("headers") or {}).items():
                if hk.lower() in ("authorization", "x-api-key") and "${" not in str(hv):
                    errs.append(f".mcp.json {name}: header {hk} must use ${{VAR}}")
            if req is None:
                errs.append(".claude/requires.yaml missing (needed when .mcp.json exists)")
                break
            cmd = s.get("command")
            if cmd and cmd not in req.get("programs", []):
                errs.append(f".mcp.json {name}: command {cmd!r} not in requires.yaml programs")
            for v in strings(s):
                for var, default in VAR.findall(v):
                    if not default and var not in req.get("env", []):
                        errs.append(f".mcp.json {name}: ${{{var}}} not in requires.yaml env")
    # 5. settings
    sp = p(".claude", "settings.json")
    if os.path.isfile(sp):
        try:
            st = json.load(open(sp, encoding="utf-8"))
        except ValueError as e:
            errs.append(f".claude/settings.json is not valid JSON: {e}")
            st = {}
        for plug, on in (st.get("enabledPlugins") or {}).items():
            if on and not LSP_ALLOWED.match(plug):
                errs.append(f"settings.json enabledPlugins: {plug} not allowed (only *-lsp@claude-plugins-official; vendor skills instead)")
        for bad in ("extraKnownMarketplaces", "enableAllProjectMcpServers"):
            if bad in st:
                errs.append(f"settings.json: {bad} not allowed in a repo")
        if (st.get("permissions") or {}).get("defaultMode") == "bypassPermissions":
            errs.append("settings.json: bypassPermissions not allowed in a repo")
        if any(SECRET_VALUE.search(v) for v in strings(st.get("env") or {})):
            errs.append("settings.json env: secret-like value")
    return errs


if __name__ == "__main__":
    root = sys.argv[1] if len(sys.argv) > 1 else "."
    errs = check(root)
    for e in errs:
        print(f"agent-config: {e}", file=sys.stderr)
    print(f"agent-config: {'FAIL' if errs else 'ok'} ({len(errs)} problem(s)) -> docs/conventions/agent-config.md in datadir/infrastructure")
    sys.exit(1 if errs else 0)
