#!/usr/bin/env python3
"""Interactive GitHub repository initializer & updater for Kodai.

What this script does:
1. First run (when no 'origin' remote exists):
   Creates a professional repository on your GitHub profile (description,
   visibility, topics, main branch) using GitHub CLI (`gh`) or a personal
   access token (`GITHUB_TOKEN`), and configures the `origin` remote.
2. Subsequent runs:
   Automatically updates `CHECKER.md` via `scripts/update_checker.py`, asks you
   for the update/commit message, stages changes, commits, and pushes to GitHub.
3. Continuous update loop:
   Keeps asking for the next update message so you can push updates seamlessly
   until you choose to exit (`quit` / `exit` / Ctrl+C).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent
CHECKER_SCRIPT = ROOT / "scripts" / "update_checker.py"

DEFAULT_REPO_NAME = "kodai"
DEFAULT_DESCRIPTION = (
    "A low-RAM, model-agnostic, cross-platform autonomous coding agent written in Rust."
)
DEFAULT_TOPICS = [
    "rust",
    "ai-agent",
    "coding-agent",
    "local-llm",
    "cross-platform",
    "low-ram",
    "mit-license",
]


def run(
    cmd: list[str],
    *,
    capture: bool = False,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    """Run a command inside the repository root."""
    return subprocess.run(
        cmd,
        cwd=ROOT,
        text=True,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
        check=check,
    )


def has_origin_remote() -> bool:
    """Return True if git remote 'origin' is already configured."""
    res = run(["git", "remote", "get-url", "origin"], capture=True, check=False)
    return res.returncode == 0 and bool(res.stdout.strip())


def ensure_main_branch() -> str:
    """Ensure the current branch is named 'main' (matches CI workflow)."""
    res = run(["git", "rev-parse", "--abbrev-ref", "HEAD"], capture=True, check=False)
    branch = res.stdout.strip() if res.returncode == 0 else "main"
    if branch in ("master", "HEAD", ""):
        run(["git", "branch", "-M", "main"], check=False)
        return "main"
    return branch


def ensure_gh_auth() -> bool:
    """Verify `gh` CLI is installed and authenticated; offer interactive login."""
    if not shutil.which("gh"):
        return False
    res = run(["gh", "auth", "status"], capture=True, check=False)
    if res.returncode == 0:
        return True

    print("\nGitHub CLI (`gh`) is not logged in yet.")
    choice = input("Log in now with `gh auth login`? [Y/n]: ").strip().lower()
    if choice in ("", "y", "yes"):
        login_res = run(["gh", "auth", "login"], check=False)
        return login_res.returncode == 0
    return False


def create_repo_via_api(
    token: str,
    name: str,
    description: str,
    private: bool,
) -> str:
    """Create a GitHub repo using the REST API and return its clone URL."""
    payload = json.dumps(
        {
            "name": name,
            "description": description,
            "private": private,
            "has_issues": True,
            "has_projects": False,
            "has_wiki": False,
        }
    ).encode("utf-8")

    req = urllib.request.Request(
        "https://api.github.com/user/repos",
        data=payload,
        method="POST",
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "Content-Type": "application/json",
            "User-Agent": "kodai-push-script",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")
        raise RuntimeError(f"GitHub API error {exc.code}: {body}") from exc

    owner = data["owner"]["login"]
    clone_url = data["clone_url"]

    # Apply topics professionally
    topics_req = urllib.request.Request(
        f"https://api.github.com/repos/{owner}/{name}/topics",
        data=json.dumps({"names": DEFAULT_TOPICS}).encode("utf-8"),
        method="PUT",
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "Content-Type": "application/json",
            "User-Agent": "kodai-push-script",
        },
    )
    try:
        urllib.request.urlopen(topics_req, timeout=30).close()
    except urllib.error.HTTPError:
        pass  # Non-fatal if topics fail

    return clone_url


def first_time_setup() -> None:
    """Create the repository on GitHub and wire up the `origin` remote."""
    print("=" * 60)
    print("  First-Time GitHub Repository Setup for Kodai")
    print("=" * 60)

    repo_name = input(f"Repository name [{DEFAULT_REPO_NAME}]: ").strip() or DEFAULT_REPO_NAME
    vis_in = input("Visibility (public/private) [public]: ").strip().lower() or "public"
    private = vis_in == "private"
    description = input(f"Description [{DEFAULT_DESCRIPTION}]: ").strip() or DEFAULT_DESCRIPTION

    ensure_main_branch()

    if ensure_gh_auth():
        vis_flag = "--private" if private else "--public"
        print(f"\nCreating GitHub repository '{repo_name}' ({vis_in})...")
        run(
            [
                "gh",
                "repo",
                "create",
                repo_name,
                vis_flag,
                "--description",
                description,
                "--source",
                ".",
                "--remote",
                "origin",
            ]
        )
        for topic in DEFAULT_TOPICS:
            run(["gh", "repo", "edit", "--add-topic", topic], check=False)
        print("Repository created and 'origin' remote configured.")
        return

    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if not token:
        print("\nNeither `gh` auth nor `GITHUB_TOKEN` is available.")
        token = input("Paste a GitHub Personal Access Token (repo scope) to continue: ").strip()
    if not token:
        print("Aborted: GitHub authentication is required to create the repository.")
        sys.exit(1)

    clone_url = create_repo_via_api(token, repo_name, description, private)
    run(["git", "remote", "add", "origin", clone_url])
    print(f"Repository created at {clone_url} and 'origin' remote configured.")


def update_checker(note: str) -> None:
    """Refresh CHECKER.md before committing."""
    if CHECKER_SCRIPT.is_file():
        run([sys.executable, str(CHECKER_SCRIPT), "--note", note], check=False)


def has_pending_changes() -> bool:
    """Return True if there are staged, unstaged, or untracked changes."""
    res = run(["git", "status", "--porcelain"], capture=True, check=True)
    return bool(res.stdout.strip())


def check_git_author_email() -> None:
    """Warn if git user.email is unset or a local placeholder (GitHub won't record contributions)."""
    res = run(["git", "config", "--get", "user.email"], capture=True, check=False)
    email = res.stdout.strip()
    if not email or email.endswith("@local.kodai") or email.endswith(".local"):
        print(
            f"\n[WARN] Current git user.email is '{email or '<unset>'}'.\n"
            "       GitHub only records contributions when commit email matches a verified\n"
            "       email on your GitHub account.\n"
            "       Fix with: git config user.email \"<your-github-email>\"\n"
        )


def untrack_target_if_present() -> None:
    """Ensure Cargo build artifacts under target/ are not tracked by git."""
    res = run(["git", "ls-files", "target"], capture=True, check=False)
    if res.returncode == 0 and res.stdout.strip():
        print("Removing tracked build artifacts under target/ from git index...")
        run(["git", "rm", "-r", "--cached", "--quiet", "target"], check=False)


def push_once(message: str) -> bool:
    """Update CHECKER.md, stage all changes, commit, and push to origin."""
    check_git_author_email()
    untrack_target_if_present()
    update_checker(message)

    if not has_pending_changes():
        print("Working tree is clean — nothing to commit.")
        branch = ensure_main_branch()
        push_res = run(["git", "push", "-u", "origin", branch], check=False)
        return push_res.returncode == 0

    run(["git", "add", "-A"])
    commit_res = run(["git", "commit", "-m", message], check=False)
    if commit_res.returncode != 0:
        print("Commit failed (possibly no staged changes).")
        return False

    branch = ensure_main_branch()
    print(f"Pushing to origin/{branch}...")
    run(["git", "push", "-u", "origin", branch])
    print("Push complete!\n")
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description="Create/push Kodai updates to GitHub.")
    parser.add_argument("-m", "--message", help="Commit/update message (skips prompt).")
    parser.add_argument("--once", action="store_true", help="Push once and exit instead of looping.")
    args = parser.parse_args()

    if not has_origin_remote():
        first_time_setup()

    if args.message:
        push_once(args.message)
        return 0

    print("\nKodai GitHub Updater ready. Type 'quit' or press Ctrl+C to exit.\n")
    while True:
        run(["git", "status", "-s"], check=False)
        try:
            msg = input("\nEnter update message to push (e.g. 'feat(core): ...'): ").strip()
        except (EOFError, KeyboardInterrupt):
            print("\nExiting.")
            break

        if msg.lower() in ("quit", "exit", "q"):
            print("Exiting.")
            break
        if not msg:
            print("Update message cannot be empty. Please enter a description.")
            continue

        push_once(msg)
        if args.once:
            break

    return 0


if __name__ == "__main__":
    sys.exit(main())
