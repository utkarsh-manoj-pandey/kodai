import os
from pathlib import Path
from typing import Any, Dict, Optional
from .base import BaseTool, ToolResult
from ..core.rust_bridge import get_rust_bridge
from ..core.permissions import get_permission_manager
from ..core.config import get_config

class ExecuteCommandTool(BaseTool):
    name = "execute_command"
    description = "Execute a shell command with real-time timeout and sandbox risk monitoring."
    parameters = {
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "The exact shell command line string to run"},
            "cwd": {"type": "string", "description": "Working directory (default current workspace)"},
            "timeout_ms": {"type": "integer", "description": "Execution timeout in milliseconds (default 30000)"},
        },
        "required": ["command"],
    }
    risk_level = "Critical"

    def __init__(self):
        self.bridge = get_rust_bridge()
        self.perm_mgr = get_permission_manager()
        self.config = get_config()

    def execute(self, command: str, cwd: Optional[str] = None, timeout_ms: int = 30000) -> ToolResult:
        perm_mode = self.config.get("permission_mode", "permissions")
        root_pass = self.config.get("root_password", None) or None

        # Check permissions
        if not self.perm_mgr.should_execute(self.name, command, permission_mode=perm_mode):
            return ToolResult(
                success=False,
                output="",
                error=f"Command execution denied by permission policy: {command}",
            )

        working_dir = cwd or self.config.get("workspace_root", str(Path.cwd()))
        res = self.bridge.execute_sandbox(command, working_dir, timeout_ms, root_pass)

        exit_code = res.get("exit_code", -1)
        stdout = res.get("stdout", "")
        stderr = res.get("stderr", "")
        duration = res.get("duration_ms", 0)
        timed_out = res.get("timed_out", False)

        combined = []
        if stdout:
            combined.append(f"STDOUT:\n{stdout}")
        if stderr:
            combined.append(f"STDERR:\n{stderr}")
        if timed_out:
            combined.append(f"[Process timed out after {timeout_ms}ms]")
        combined.append(f"[Exit code: {exit_code}, Duration: {duration}ms]")

        full_output = "\n".join(combined)
        return ToolResult(
            success=(exit_code == 0),
            output=full_output,
            error=None if exit_code == 0 else f"Command failed with exit code {exit_code}",
            data=res,
        )

class RunTestsTool(BaseTool):
    name = "run_tests"
    description = "Automatically detect and run tests (pytest, cargo test, npm test) in the workspace."
    parameters = {
        "type": "object",
        "properties": {
            "test_command": {"type": "string", "description": "Optional specific test command (e.g. 'pytest tests/test_core.py')"},
            "cwd": {"type": "string", "description": "Directory to run tests in"},
        },
    }
    risk_level = "Warn"

    def __init__(self):
        self.exec_tool = ExecuteCommandTool()
        self.config = get_config()

    def execute(self, test_command: Optional[str] = None, cwd: Optional[str] = None) -> ToolResult:
        working_dir = cwd or self.config.get("workspace_root", str(Path.cwd()))
        p = Path(working_dir)

        cmd = test_command
        if not cmd:
            if (p / "Cargo.toml").exists():
                cmd = "cargo test"
            elif (p / "pytest.ini").exists() or (p / "tests").exists() or (p / "pyproject.toml").exists():
                cmd = "pytest"
            elif (p / "package.json").exists():
                cmd = "npm test"
            else:
                return ToolResult(success=False, output="", error="No known test runner detected (Cargo, Pytest, or NPM). Specify test_command.")

        return self.exec_tool.execute(command=cmd, cwd=working_dir, timeout_ms=60000)
