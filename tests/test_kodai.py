import os
import tempfile
import pytest
from pathlib import Path

from kodai.db.connection import Database
from kodai.db.repository import Repository
from kodai.core.config import Config, get_config
from kodai.core.rust_bridge import get_rust_bridge
from kodai.core.permissions import PermissionManager, PermissionDecision
from kodai.agent.modes import AgentMode
from kodai.agent.planner import Planner
from kodai.agent.orchestrator import AgentOrchestrator
from kodai.tools import get_default_registry
from kodai.tools.file_tools import ReadFileTool, WriteFileTool, EditFileTool, RollbackFileTool
from kodai.tools.search_tools import SearchCodeTool, FindFilesTool
from kodai.tools.terminal_tools import ExecuteCommandTool
from kodai.tools.web_tools import WebSearchTool, FetchWebPageTool
from kodai.llm.base import BaseLLMProvider, LLMResponse, ToolCall
from kodai.llm.factory import get_llm_provider
from kodai.gui.server import KodaiWebServer

class MockLLM(BaseLLMProvider):
    def __init__(self, plan_text="Plan Content", response_text="Answer"):
        super().__init__("mock-model")
        self.plan_text = plan_text
        self.response_text = response_text

    def generate(self, messages, tools=None, temperature=0.2):
        for m in messages:
            content = m.get("content", "")
            if "Architect" in content or "Strategic Architect" in content:
                return LLMResponse(content=self.plan_text, model="mock")
        return LLMResponse(content=self.response_text, model="mock")

    def stream(self, messages, tools=None, temperature=0.2):
        yield self.response_text

def test_sqlite_repository():
    with tempfile.NamedTemporaryFile(suffix=".db") as f:
        repo = Repository(f.name)

        # Settings
        repo.set_setting("theme", "Nord Aurora")
        assert repo.get_setting("theme") == "Nord Aurora"

        # Conversations & Messages
        cid = repo.create_conversation("Test Session", agent_mode="planning")
        assert cid is not None
        mid = repo.add_message(cid, "user", "Hello Kodai", tokens=5)
        assert mid is not None
        msgs = repo.get_messages(cid)
        assert len(msgs) == 1
        assert msgs[0]["content"] == "Hello Kodai"

        # Plans
        pid = repo.save_plan(cid, "Test Plan", "# Plan Title\n1. **Step 1: Init** - Do setup", "draft")
        plan = repo.get_latest_plan(cid)
        assert plan is not None
        assert plan["title"] == "Test Plan"

        # Snapshots
        repo.record_file_snapshot("/tmp/file.txt", "old", "new", "diff")
        snap = repo.get_latest_snapshot("/tmp/file.txt")
        assert snap["before_content"] == "old"
        assert snap["after_content"] == "new"

def test_rust_bridge_primitives():
    bridge = get_rust_bridge()
    assert bridge._lib is not None

    # Token counter
    tokens = bridge.count_tokens("function calculateSum(a, b) { return a + b; }")
    assert tokens > 0

    # Diff generation
    old_code = "line 1\nline 2\nline 3\n"
    new_code = "line 1\nmodified line 2\nline 3\n"
    diff = bridge.generate_diff(old_code, new_code, "test.js")
    assert "modified line 2" in diff["diff_text"]
    assert diff["additions"] >= 1
    assert diff["deletions"] >= 1

    # Surgical editing
    edit_res = bridge.apply_surgical_edit(old_code, "line 2", "replaced line 2", "test.js")
    assert edit_res["success"] is True
    assert "replaced line 2" in edit_res["modified_content"]

    # Tree rendering
    tree = bridge.render_tree(".", max_depth=2)
    assert len(tree) > 0

    # Sandboxed execution
    cmd_res = bridge.execute_sandbox("echo 'Rust sandbox active'", None, 5000)
    assert cmd_res["exit_code"] == 0
    assert "Rust sandbox active" in cmd_res["stdout"]

def test_file_tools_and_rollback():
    with tempfile.TemporaryDirectory() as tmpdir:
        repo = Repository()
        test_file = Path(tmpdir) / "app.py"

        # Write
        writer = WriteFileTool(repo)
        w_res = writer.execute(str(test_file), "def hello():\n    return 42\n")
        assert w_res.success is True
        assert test_file.exists()

        # Read
        reader = ReadFileTool()
        r_res = reader.execute(str(test_file))
        assert r_res.success is True
        assert "def hello" in r_res.output

        # Surgical Edit
        editor = EditFileTool(repo)
        e_res = editor.execute(str(test_file), "return 42", "return 100")
        assert e_res.success is True
        assert "return 100" in test_file.read_text()

        # Rollback
        rollback = RollbackFileTool(repo)
        rb_res = rollback.execute(str(test_file))
        assert rb_res.success is True
        assert "return 42" in test_file.read_text()

def test_permission_risk_classification():
    pm = PermissionManager()
    assert pm.classify_risk("read_file") == "Safe"
    assert pm.classify_risk("write_file") == "Warn"
    assert pm.classify_risk("execute_command", "rm -rf ./build") == "Critical"
    assert pm.classify_risk("execute_command", "git status") == "Safe"
    assert pm.classify_risk("execute_command", "pytest") == "Warn"

def test_planning_mode():
    mock_plan = (
        "# Implementation Plan: Build CLI Tool\n\n"
        "### 1. Architectural Strategy\n- Build modular CLI\n\n"
        "### 2. Files to Modify or Create\n- `src/main.py`\n\n"
        "### 3. Step-by-Step Implementation Sequence\n"
        "1. **Step 1: Setup Architecture** - Initialize modules\n"
        "2. **Step 2: Add Commands** - Implement parser\n"
    )
    llm = MockLLM(plan_text=mock_plan)
    with tempfile.NamedTemporaryFile(suffix=".db") as f:
        repo = Repository(f.name)
        cid = repo.create_conversation("Planning Test", agent_mode="planning")
        planner = Planner(llm=llm, repo=repo)
        plan = planner.generate_plan("Build CLI tool", cid)

        assert plan["title"] == "Build CLI Tool"
        assert len(plan["steps"]) >= 2
        assert plan["steps"][0]["title"] == "Setup Architecture"

def test_orchestrator_modes():
    mock_plan = (
        "# Implementation Plan: Create API\n\n"
        "### 1. Architectural Strategy\n- Fast architecture\n\n"
        "### 2. Files to Modify or Create\n- `api.py`\n\n"
        "### 3. Step-by-Step Implementation Sequence\n"
        "1. **Step 1: Init App** - Create app instance\n"
    )
    llm = MockLLM(plan_text=mock_plan, response_text="Code written successfully.")

    with tempfile.NamedTemporaryFile(suffix=".db") as f:
        repo = Repository(f.name)

        # 1. Planning mode test
        orch_plan = AgentOrchestrator(llm=llm, repo=repo, mode=AgentMode.PLANNING)
        cid1 = repo.create_conversation("Plan Mode Test", agent_mode="planning")
        res1 = orch_plan.run("Create REST API", cid1)
        assert "Implementation Plan" in res1
        assert "Planning Mode" in res1

        # 2. Execution mode test
        orch_exec = AgentOrchestrator(llm=llm, repo=repo, mode=AgentMode.EXECUTION)
        cid2 = repo.create_conversation("Exec Mode Test", agent_mode="execution")
        res2 = orch_exec.run("Implement user endpoint", cid2)
        assert res2 == "Code written successfully."

        # 3. Planning + Execution mode test (phase 1: waiting for approval)
        orch_both = AgentOrchestrator(llm=llm, repo=repo, mode=AgentMode.PLANNING_EXECUTION)
        cid3 = repo.create_conversation("Both Mode Test", agent_mode="planning_execution")
        events = []
        res3 = orch_both.run("Build full app", cid3, on_event=lambda e: events.append(e.type))
        assert "waiting_plan_approval" in events
        assert "Planning Phase" in res3

def test_search_and_find_tools():
    searcher = SearchCodeTool()
    res = searcher.execute("Cargo", path=".", max_results=10)
    assert res.success is True
    assert len(res.output) > 0

    finder = FindFilesTool()
    f_res = finder.execute("Cargo.toml", path=".")
    assert f_res.success is True
    assert "Cargo.toml" in f_res.output

def test_web_tools():
    search_tool = WebSearchTool()
    s_res = search_tool.execute("python sqlite tutorial", max_results=2)
    assert s_res.success is True
    assert len(s_res.output) > 0

    scraper = FetchWebPageTool()
    f_res = scraper.execute("https://example.com", max_length=500)
    assert f_res.success is True
    assert "Example Domain" in f_res.output

def test_gui_system_stats():
    server = KodaiWebServer()
    stats = server.get_system_stats()
    assert "ram_used_mb" in stats
    assert "ram_total_mb" in stats
    assert "cpu_percent" in stats
    assert stats["rust_engine_loaded"] is True
