import re
from typing import Callable, Dict, Optional, Set
from .rust_bridge import get_rust_bridge
from ..db.repository import Repository

class PermissionDecision:
    ALLOW_ONCE = "allow_once"
    ALLOW_CHAT = "allow_chat"
    ALWAYS_ALLOW = "always_allow"
    DENY = "deny"

class PermissionManager:
    def __init__(self, repo: Optional[Repository] = None):
        self.repo = repo or Repository()
        self.bridge = get_rust_bridge()
        self.session_allowed_patterns: Set[str] = set()
        self.interactive_callback: Optional[Callable[[str, str, str], str]] = None

    def classify_risk(self, command_or_tool: str, action_details: str = "") -> str:
        # Check tool type
        if command_or_tool in ["read_file", "list_dir", "file_tree", "search_code", "find_files", "web_search", "fetch_web_page", "git_status", "git_diff", "git_log"]:
            return "Safe"

        if command_or_tool in ["write_file", "edit_file", "delete_file"]:
            return "Warn"

        if command_or_tool in ["execute_command", "run_tests", "terminal"]:
            # Use Rust sandbox classifier for shell commands
            res = self.bridge.execute_sandbox(f"echo test", None, 100) # test dummy
            cmd = action_details.strip()
            # Fast check
            lower = cmd.lower()
            if any(k in lower for k in ["rm ", "rmdir", "sudo", "mkfs", "chmod -r", "chown -r", "kill", "reboot", "git reset --hard", "git push", "curl", "wget", "apt", "pacman"]):
                return "Critical"
            if any(k in lower for k in ["cargo check", "python", "pytest", "cat", "ls", "grep", "git status"]):
                return "Safe" if "status" in lower or "ls" in lower or "cat" in lower else "Warn"
            return "Critical"

        return "Warn"

    def should_execute(
        self,
        tool_name: str,
        action_details: str,
        permission_mode: str = "permissions",
        conversation_id: Optional[str] = None,
    ) -> bool:
        if permission_mode == "run_freely":
            return True

        risk = self.classify_risk(tool_name, action_details)
        if risk == "Safe":
            return True

        # Check persistent cache
        cached = self.repo.is_permission_cached(action_details)
        if cached == PermissionDecision.ALWAYS_ALLOW:
            return True
        if cached == PermissionDecision.DENY:
            return False

        # Check session cache
        if action_details in self.session_allowed_patterns:
            return True

        # If interactive callback provided (CLI or Web UI), prompt user
        if self.interactive_callback:
            decision = self.interactive_callback(tool_name, action_details, risk)
            if decision == PermissionDecision.ALLOW_ONCE:
                return True
            elif decision == PermissionDecision.ALLOW_CHAT:
                self.session_allowed_patterns.add(action_details)
                return True
            elif decision == PermissionDecision.ALWAYS_ALLOW:
                self.session_allowed_patterns.add(action_details)
                self.repo.cache_permission(action_details, PermissionDecision.ALWAYS_ALLOW)
                return True
            else:
                return False

        # If non-interactive and Critical/Warn, deny by default in permissions mode
        return False

_global_permission_manager: Optional[PermissionManager] = None

def get_permission_manager() -> PermissionManager:
    global _global_permission_manager
    if _global_permission_manager is None:
        _global_permission_manager = PermissionManager()
    return _global_permission_manager
