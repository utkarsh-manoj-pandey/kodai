#!/usr/bin/env python3
"""Automated compliance and progress checker for Kodai.

Reads the specification in `instructions/README/`, inspects the current
repository state (crates, lints, safety rules, tests, git status), and
regenerates `CHECKER.md` atomically while preserving the update history log.

Usage:
    python3 scripts/update_checker.py
    python3 scripts/update_checker.py --note "Completed M00 workspace"
    python3 scripts/update_checker.py --run-cargo --note "Verified M00 quality gate"
"""

from __future__ import annotations

import argparse
import datetime as dt
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INSTRUCTIONS_DIR = ROOT / "instructions" / "README"
PROGRESS_FILE = INSTRUCTIONS_DIR / "PROGRESS.md"
CHECKER_FILE = ROOT / "CHECKER.md"

EXPECTED_CRATES = [
    "kodai-cli",
    "kodai-core",
    "kodai-context",
    "kodai-providers",
    "kodai-engine",
    "kodai-models",
    "kodai-edit",
    "kodai-index",
    "kodai-tools",
    "kodai-verify",
    "kodai-safety",
    "kodai-sandbox",
    "kodai-governor",
    "kodai-shadow",
    "kodai-ledger",
    "kodai-mcp",
    "kodai-plugins",
    "kodai-tui",
    "kodai-testutil",
]

UNSAFE_ALLOWLIST_CRATES = {"kodai-sandbox"}
UNSAFE_ALLOWLIST_FILES = {"crates/kodai-sandbox/src/process_tree.rs"}

# Match markdown table cell separator `|` not preceded by an odd number of backslashes.
ESCAPED_PIPE_RE = re.compile(r"(?<!\\)\|")
TEST_ATTR_RE = re.compile(r"#\[cfg\((?:test|all\(test\b[^)]*\))\)\]")
BANNED_TELEMETRY_RE = re.compile(
    r'\b(sentry|posthog|segment-analytics|google-analytics|mixpanel|amplitude|opentelemetry)\b',
    re.IGNORECASE,
)


def run_cmd(cmd: list[str], cwd: Path = ROOT, timeout: int = 120) -> tuple[int, str]:
    """Run a command and return (exit_code, combined_output)."""
    try:
        proc = subprocess.run(
            cmd,
            cwd=cwd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=timeout,
            check=False,
        )
        return proc.returncode, proc.stdout.strip()
    except (OSError, subprocess.TimeoutExpired) as exc:
        return 1, str(exc)


def get_git_info() -> dict[str, str]:
    """Collect current git branch, short commit hash, and dirty state."""
    _, branch = run_cmd(["git", "rev-parse", "--abbrev-ref", "HEAD"])
    rc, commit = run_cmd(["git", "rev-parse", "--short", "HEAD"])
    if rc != 0:
        commit = "uncommitted"
    _, status = run_cmd(["git", "status", "--porcelain"])
    dirty_count = len([line for line in status.splitlines() if line.strip()])
    return {
        "branch": branch or "unknown",
        "commit": commit or "unknown",
        "dirty_count": str(dirty_count),
    }


def _split_md_row(line: str) -> list[str]:
    stripped = line.strip()
    if stripped.startswith("|"):
        stripped = stripped[1:]
    if stripped.endswith("|") and not stripped.endswith("\\|"):
        stripped = stripped[:-1]
    return [cell.replace("\\|", "|").strip() for cell in ESCAPED_PIPE_RE.split(stripped)]


def parse_progress_md() -> tuple[str, list[dict[str, str]], list[dict[str, str]]]:
    """Parse current milestone, milestone table, and originals table from PROGRESS.md."""
    if not PROGRESS_FILE.exists():
        return "UNKNOWN", [], []

    text = PROGRESS_FILE.read_text(encoding="utf-8")
    current = "M00"
    m = re.search(r"\*\*Current milestone:\*\*\s*(.+)", text)
    if m:
        current = m.group(1).strip()

    milestones: list[dict[str, str]] = []
    originals: list[dict[str, str]] = []

    section = None
    for line in text.splitlines():
        if line.startswith("## Milestones"):
            section = "milestones"
            continue
        if line.startswith("## Originals tracker"):
            section = "originals"
            continue
        if line.startswith("## "):
            section = None
            continue

        if line.startswith("|") and not line.startswith("|---") and not line.startswith("| ID"):
            parts = _split_md_row(line)
            if section == "milestones" and len(parts) >= 5:
                milestones.append(
                    {
                        "id": parts[0],
                        "title": parts[1],
                        "status": parts[2],
                        "date": parts[3],
                        "notes": parts[4],
                    }
                )
            elif section == "originals" and len(parts) >= 4:
                originals.append(
                    {
                        "id": parts[0],
                        "name": parts[1],
                        "milestone": parts[2],
                        "status": parts[3],
                    }
                )

    return current, milestones, originals


def _strip_comments_and_strings(source: str) -> list[tuple[int, str]]:
    """Strip Rust `//` and `/* */` comments and string literals while keeping line numbers."""
    out_lines: list[list[str]] = [[]]
    i = 0
    n = len(source)
    block_depth = 0
    line_comment = False
    in_string = False
    escaped = False

    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if line_comment:
            if ch == "\n":
                line_comment = False
                out_lines.append([])
            i += 1
            continue
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
                continue
            if ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
                continue
            if ch == "\n":
                out_lines.append([])
            i += 1
            continue
        if in_string:
            if ch == "\n":
                out_lines.append([])
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_string = False
            i += 1
            continue
        if ch == "/" and nxt == "/":
            line_comment = True
            i += 2
            continue
        if ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
            continue
        if ch == '"':
            in_string = True
            out_lines[-1].append('""')
            i += 1
            continue
        if ch == "\n":
            out_lines.append([])
            i += 1
            continue
        out_lines[-1].append(ch)
        i += 1

    return [(idx + 1, "".join(chars)) for idx, chars in enumerate(out_lines)]


def check_crates() -> tuple[bool, str]:
    """Verify all 19 crates from 22_repo_layout.md exist."""
    crates_dir = ROOT / "crates"
    if not crates_dir.is_dir():
        return False, "crates/ directory not created yet (0/19 crates)"
    missing = [c for c in EXPECTED_CRATES if not (crates_dir / c / "Cargo.toml").is_file()]
    present = len(EXPECTED_CRATES) - len(missing)
    if missing:
        return False, f"{present}/19 crates present; missing: {', '.join(missing[:5])}"
    return True, f"All {len(EXPECTED_CRATES)}/19 crates present"


def check_unsafe_policy() -> tuple[bool, str]:
    """Verify `#![forbid(unsafe_code)]` across crates and scan all `src/**/*.rs` for unsafe."""
    crates_dir = ROOT / "crates"
    if not crates_dir.is_dir():
        return False, "crates/ directory not created yet"

    violations: list[str] = []
    checked = 0
    for crate in EXPECTED_CRATES:
        lib_rs = crates_dir / crate / "src" / "lib.rs"
        if not lib_rs.is_file():
            continue
        checked += 1
        code = "\n".join(line for _, line in _strip_comments_and_strings(lib_rs.read_text(encoding="utf-8")))
        if crate in UNSAFE_ALLOWLIST_CRATES:
            if "#![deny(unsafe_code)]" not in code and "#![forbid(unsafe_code)]" not in code:
                violations.append(f"{crate}: missing #![deny(unsafe_code)]")
        else:
            if "#![forbid(unsafe_code)]" not in code:
                violations.append(f"{crate}: missing #![forbid(unsafe_code)]")

        for rs_file in (crates_dir / crate / "src").rglob("*.rs"):
            rel = rs_file.relative_to(ROOT).as_posix()
            if rel in UNSAFE_ALLOWLIST_FILES:
                continue
            cleaned = "\n".join(line for _, line in _strip_comments_and_strings(rs_file.read_text(encoding="utf-8")))
            if "#![allow(unsafe_code)]" in cleaned or "#[allow(unsafe_code)]" in cleaned:
                violations.append(f"{rel}: unexpected allow(unsafe_code)")
            if re.search(r"\bunsafe\s*(\{|fn\b|impl\b|trait\b)", cleaned):
                violations.append(f"{rel}: unsafe block/item outside allowlist")

    if checked == 0:
        return False, "No crate lib.rs files found yet"
    if violations:
        return False, f"{len(violations)} violation(s): {'; '.join(violations[:4])}"
    return True, f"Verified across {checked} crate(s) (all src/**/*.rs scanned)"


def check_unwrap_policy() -> tuple[bool, str]:
    """Scan non-test Rust source files for .unwrap() calls (handling comments, strings, and brace-less #[cfg(test)])."""
    crates_dir = ROOT / "crates"
    if not crates_dir.is_dir():
        return False, "crates/ directory not created yet"

    hits: list[str] = []
    for rs_file in crates_dir.rglob("*.rs"):
        rel = rs_file.relative_to(ROOT).as_posix()
        if "/tests/" in rel or rel.endswith("_test.rs"):
            continue
        lines = _strip_comments_and_strings(rs_file.read_text(encoding="utf-8"))
        pending_cfg_test = False
        test_brace_depth: int | None = None
        for idx, code in lines:
            stripped = code.strip()
            if test_brace_depth is None:
                if TEST_ATTR_RE.search(stripped):
                    pending_cfg_test = True
                    if "{" in code:
                        test_brace_depth = code.count("{") - code.count("}")
                        pending_cfg_test = False
                        if test_brace_depth <= 0:
                            test_brace_depth = None
                    elif stripped.endswith(";") and not stripped.startswith("#["):
                        pending_cfg_test = False
                    continue
                if pending_cfg_test:
                    if stripped.startswith("#["):
                        continue
                    if "{" in code:
                        test_brace_depth = code.count("{") - code.count("}")
                        pending_cfg_test = False
                        if test_brace_depth <= 0:
                            test_brace_depth = None
                    elif ";" in code:
                        pending_cfg_test = False
                    continue
                if ".unwrap(" in code:
                    hits.append(f"{rel}:{idx}")
            else:
                test_brace_depth += code.count("{") - code.count("}")
                if test_brace_depth <= 0:
                    test_brace_depth = None

    if hits:
        return False, f"Found .unwrap() in non-test code: {', '.join(hits[:5])}"
    return True, "0 .unwrap() calls in non-test code"


def check_paths_abstraction() -> tuple[bool, str]:
    """Verify directories:: / dirs:: / dirs_next:: is only used inside kodai-core/src/paths.rs."""
    crates_dir = ROOT / "crates"
    if not crates_dir.is_dir():
        return False, "crates/ directory not created yet"

    violations = []
    for rs_file in crates_dir.rglob("*.rs"):
        rel = rs_file.relative_to(ROOT).as_posix()
        if rel == "crates/kodai-core/src/paths.rs":
            continue
        for _, code in _strip_comments_and_strings(rs_file.read_text(encoding="utf-8")):
            if "directories::" in code or "dirs::" in code or "dirs_next::" in code:
                violations.append(rel)
                break

    if violations:
        return False, f"Direct dir lookup outside Paths: {', '.join(violations[:5])}"
    return True, "No direct directories::/dirs::/dirs_next:: usage outside kodai-core/src/paths.rs"


def check_no_telemetry() -> tuple[bool, str]:
    """Verify MIT LICENSE exists and no banned telemetry crate is declared in any Cargo.toml or code."""
    if not (ROOT / "LICENSE").exists():
        return False, "LICENSE file missing"
    hits = []
    manifests = [ROOT / "Cargo.toml"]
    crates_dir = ROOT / "crates"
    if crates_dir.is_dir():
        manifests.extend(sorted(crates_dir.glob("*/Cargo.toml")))
    fuzz_manifest = ROOT / "fuzz" / "Cargo.toml"
    if fuzz_manifest.is_file():
        manifests.append(fuzz_manifest)

    for mf in manifests:
        if not mf.is_file():
            continue
        rel = mf.relative_to(ROOT).as_posix()
        for line_no, raw in enumerate(mf.read_text(encoding="utf-8").splitlines(), start=1):
            stripped = raw.split("#", 1)[0]
            m = BANNED_TELEMETRY_RE.search(stripped)
            if m:
                hits.append(f"{rel}:{line_no}:{m.group(1)}")

    if crates_dir.is_dir():
        for rs_file in crates_dir.rglob("*.rs"):
            rel = rs_file.relative_to(ROOT).as_posix()
            for line_no, code in _strip_comments_and_strings(rs_file.read_text(encoding="utf-8")):
                if "sentry::" in code or "posthog" in code.lower() or "opentelemetry" in code.lower():
                    hits.append(f"{rel}:{line_no}")

    if hits:
        return False, f"Potential telemetry reference(s): {', '.join(hits[:5])}"
    return True, f"MIT LICENSE present; 0 telemetry crate/API hits across {len(manifests)} manifests"


def check_repo_files() -> tuple[bool, str]:
    """Verify essential root repository files exist."""
    required = [
        "Cargo.toml",
        "README.md",
        "LICENSE",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "SECURITY.md",
        "CODE_OF_CONDUCT.md",
        "AGENTS.md",
        "rustfmt.toml",
        "clippy.toml",
        "docs/UNSAFE_REGISTRY.md",
        ".gitignore",
        ".gitattributes",
        "deny.toml",
        "rust-toolchain.toml",
        "kodai.example.toml",
        ".github/workflows/ci.yml",
    ]
    missing = [f for f in required if not (ROOT / f).exists()]
    if missing:
        return False, f"Missing: {', '.join(missing[:6])}"
    return True, f"All {len(required)}/{len(required)} root repo files present"


def run_cargo_checks() -> dict[str, tuple[bool, str]]:
    """Run cargo fmt, clippy, and test."""
    results: dict[str, tuple[bool, str]] = {}
    if not (ROOT / "Cargo.toml").is_file():
        for name in ("cargo fmt", "cargo clippy", "cargo test"):
            results[name] = (False, "Cargo.toml not present yet")
        return results

    rc_fmt, out_fmt = run_cmd(["cargo", "fmt", "--all", "--", "--check"])
    results["cargo fmt"] = (rc_fmt == 0, "Clean" if rc_fmt == 0 else out_fmt.splitlines()[-1] if out_fmt else "Failed")

    rc_clippy, out_clippy = run_cmd(["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])
    results["cargo clippy"] = (
        rc_clippy == 0,
        "0 warnings" if rc_clippy == 0 else (out_clippy.splitlines()[-1] if out_clippy else "Failed"),
    )

    rc_test, out_test = run_cmd(["cargo", "test", "--workspace"])
    results["cargo test"] = (
        rc_test == 0,
        "All workspace tests passed" if rc_test == 0 else (out_test.splitlines()[-1] if out_test else "Failed"),
    )
    return results


def extract_existing_history() -> list[str]:
    """Preserve existing update history rows from CHECKER.md if present."""
    if not CHECKER_FILE.exists():
        return []
    text = CHECKER_FILE.read_text(encoding="utf-8")
    rows: list[str] = []
    in_history = False
    for line in text.splitlines():
        if line.startswith("## Update & Milestone History"):
            in_history = True
            continue
        if in_history and line.startswith("## "):
            break
        if in_history and line.startswith("|") and not line.startswith("|---") and not line.startswith("| Timestamp"):
            rows.append(line)
    return rows


def render_checker_md(
    git_info: dict[str, str],
    current_milestone: str,
    milestones: list[dict[str, str]],
    originals: list[dict[str, str]],
    checks: list[tuple[str, str, bool, str]],
    history_rows: list[str],
    note: str | None,
) -> str:
    now = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
    done_full = sum(1 for m in milestones if m["status"].strip() == "DONE")
    done_gaps = sum(1 for m in milestones if m["status"].startswith("DONE (with gaps)"))
    done_count = done_full + done_gaps
    total_m = len(milestones) or 14
    orig_done = sum(1 for o in originals if o["status"].startswith("DONE"))
    total_o = len(originals) or 26

    if note:
        safe_note = note.replace("|", "\\|").strip()
        new_row = f"| {now} | `{git_info['commit']}` | {current_milestone} | {safe_note} |"
        history_rows = [new_row] + history_rows

    if not history_rows:
        history_rows = [f"| {now} | `{git_info['commit']}` | {current_milestone} | Initialized CHECKER.md tracking system |"]

    lines: list[str] = [
        "# CHECKER.md — Kodai Spec Compliance & Progress Report",
        "",
        "> **Auto-maintained by [`scripts/update_checker.py`](scripts/update_checker.py)** against [`instructions/README/`](instructions/README/00_START_HERE.md).",
        "> This file is updated after every milestone completion and before/during every repository update.",
        "",
        "## Executive Summary",
        "",
        f"- **Last Checked:** {now}",
        f"- **Git Branch / Commit:** `{git_info['branch']}` @ `{git_info['commit']}` (uncommitted changes: {git_info['dirty_count']})",
        f"- **Current Milestone:** {current_milestone}",
        f"- **Milestones Completed:** {done_count} / {total_m} ({done_full} full, {done_gaps} with gaps)",
        f"- **Kodai Originals Completed:** {orig_done} / {total_o}",
        "",
        "---",
        "",
        "## 1. Non-Negotiable Rules & Spec Compliance",
        "",
        "| Rule / Spec Requirement | Source | Status | Verification Detail |",
        "|---|---|---|---|",
    ]

    for rule, source, passed, detail in checks:
        badge = "PASS" if passed else "PENDING / FAIL"
        lines.append(f"| {rule} | `{source}` | **{badge}** | {detail} |")

    lines.extend(
        [
            "",
            "---",
            "",
            "## 2. Milestone Progress Report (`instructions/README/PROGRESS.md`)",
            "",
            "| ID | Title | Status | Date | Notes / Gaps |",
            "|---|---|---|---|---|",
        ]
    )

    for m in milestones:
        lines.append(f"| {m['id']} | {m['title']} | {m['status']} | {m['date']} | {m['notes']} |")

    lines.extend(
        [
            "",
            "---",
            "",
            "## 3. Kodai Originals Tracker (K1–K26)",
            "",
            "| ID | Name | Target Milestone | Status |",
            "|---|---|---|---|",
        ]
    )

    for o in originals:
        lines.append(f"| {o['id']} | {o['name']} | {o['milestone']} | {o['status']} |")

    lines.extend(
        [
            "",
            "---",
            "",
            "## Update & Milestone History",
            "",
            "| Timestamp | Commit | Milestone | Update Summary |",
            "|---|---|---|---|",
        ]
    )
    lines.extend(history_rows[:50])
    lines.extend(
        [
            "",
            "---",
            "",
            "## How This System Stays Updated",
            "",
            "1. **Automatic on Milestone Completion:** Run `python3 scripts/update_checker.py --run-cargo --note \"Completed Mxx\"`.",
            "2. **Local Git Hook (optional):** `.git/hooks/post-commit` or manual invocation keeps `CHECKER.md` in sync.",
            "",
        ]
    )

    return "\n".join(lines)


def write_atomic(path: Path, content: str) -> None:
    """Write text atomically using a temporary file in the same directory."""
    with tempfile.NamedTemporaryFile(
        mode="w", encoding="utf-8", dir=path.parent, prefix=".checker.", suffix=".tmp", delete=False
    ) as tmp:
        tmp.write(content)
        tmp_path = Path(tmp.name)
    tmp_path.replace(path)


def main() -> int:
    parser = argparse.ArgumentParser(description="Update CHECKER.md against instructions/README.")
    parser.add_argument("--note", help="Short summary of the update or milestone completed.")
    parser.add_argument("--run-cargo", action="store_true", help="Also run cargo fmt, clippy, and test.")
    args = parser.parse_args()

    git_info = get_git_info()
    current_milestone, milestones, originals = parse_progress_md()

    checks: list[tuple[str, str, bool, str]] = []
    ok, detail = check_repo_files()
    checks.append(("Root repo files & CI workflow", "22_repo_layout.md", ok, detail))

    ok, detail = check_crates()
    checks.append(("All 19 workspace crates present", "22_repo_layout.md", ok, detail))

    ok, detail = check_unsafe_policy()
    checks.append(("`#![forbid(unsafe_code)]` policy", "21_ai_builder_rules.md", ok, detail))

    ok, detail = check_unwrap_policy()
    checks.append(("No `.unwrap()` in non-test code", "21_ai_builder_rules.md", ok, detail))

    ok, detail = check_paths_abstraction()
    checks.append(("No `dirs::`/`directories::` outside `Paths`", "M00_workspace_and_ci.md", ok, detail))

    ok, detail = check_no_telemetry()
    checks.append(("MIT License & No Telemetry", "00_START_HERE.md §1", ok, detail))

    if args.run_cargo:
        cargo_res = run_cargo_checks()
        for name, (c_ok, c_detail) in cargo_res.items():
            checks.append((f"Quality gate: `{name}`", "00_START_HERE.md §6", c_ok, c_detail))

    history_rows = extract_existing_history()
    content = render_checker_md(
        git_info=git_info,
        current_milestone=current_milestone,
        milestones=milestones,
        originals=originals,
        checks=checks,
        history_rows=history_rows,
        note=args.note,
    )
    write_atomic(CHECKER_FILE, content)
    all_ok = all(passed for _, _, passed, _ in checks)
    status = "PASS" if all_ok else "FAIL"
    print(f"Updated {CHECKER_FILE} (milestone: {current_milestone}, status: {status})")
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
