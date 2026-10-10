import subprocess
from pathlib import Path
from typing import Optional
from .base import BaseTool, ToolResult
from ..core.config import get_config

class GitStatusTool(BaseTool):
    name = "git_status"
    description = "Show the working tree status of the git repository."
    parameters = {"type": "object", "properties": {}}
    risk_level = "Safe"

    def execute(self) -> ToolResult:
        workspace = get_config().get("workspace_root", str(Path.cwd()))
        try:
            out = subprocess.check_output(["git", "status", "-s"], cwd=workspace, text=True, stderr=subprocess.STDOUT)
            if not out.strip():
                return ToolResult(success=True, output="Clean working tree, no uncommitted changes.")
            return ToolResult(success=True, output=out)
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))

class GitDiffTool(BaseTool):
    name = "git_diff"
    description = "Show changes between commits, commit and working tree, etc."
    parameters = {
        "type": "object",
        "properties": {
            "staged": {"type": "boolean", "description": "Show staged changes if true"},
        },
    }
    risk_level = "Safe"

    def execute(self, staged: bool = False) -> ToolResult:
        workspace = get_config().get("workspace_root", str(Path.cwd()))
        args = ["git", "diff"]
        if staged:
            args.append("--staged")
        try:
            out = subprocess.check_output(args, cwd=workspace, text=True, stderr=subprocess.STDOUT)
            if not out.strip():
                return ToolResult(success=True, output="No git diff found.")
            return ToolResult(success=True, output=out)
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))
