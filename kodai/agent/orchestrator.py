import json
import time
from typing import Any, Callable, Dict, List, Optional
from .modes import AgentMode
from .planner import Planner
from ..core.config import get_config
from ..core.permissions import get_permission_manager
from ..core.rust_bridge import get_rust_bridge
from ..db.repository import Repository
from ..llm.base import BaseLLMProvider, ToolCall
from ..tools import get_default_registry
from ..tools.base import ToolResult

AGENT_SYSTEM_PROMPT = """You are Kodai, an ultra-fast, low-RAM local AI coding agent built in Python and Rust.
You have native access to the workspace via tools.

Guidelines:
1. When asked to code, inspect relevant files using read_file, search_code, or file_tree before modifying them.
2. For editing files, prefer edit_file with unique target blocks and exact indentation.
3. For creating new files, use write_file.
4. For executing shell commands, use execute_command. Be mindful of command permissions and sandboxing.
5. If current live information, recent library docs, or web errors are needed, use web_search and fetch_web_page.
6. Verify your changes when appropriate by running tests or inspecting git diff.
7. Be concise, direct, and pragmatic in your responses.
"""

class AgentEvent:
    def __init__(self, event_type: str, data: Any = None):
        self.type = event_type
        self.data = data

class AgentOrchestrator:
    def __init__(
        self,
        llm: BaseLLMProvider,
        repo: Optional[Repository] = None,
        mode: Optional[AgentMode] = None,
    ):
        self.llm = llm
        self.repo = repo or Repository()
        self.config = get_config()
        self.bridge = get_rust_bridge()
        self.perm_mgr = get_permission_manager()
        self.tools = get_default_registry()
        self.planner = Planner(llm=self.llm, repo=self.repo)

        config_mode = self.config.get("agent_mode", "planning_execution")
        self.mode = mode or AgentMode.from_str(config_mode)

    def run(
        self,
        user_query: str,
        conversation_id: str,
        on_event: Optional[Callable[[AgentEvent], None]] = None,
        existing_plan_content: Optional[str] = None,
    ) -> str:
        def emit(event_type: str, data: Any = None):
            if on_event:
                on_event(AgentEvent(event_type, data))

        # 1. Record user message in SQLite
        tokens = self.bridge.count_tokens(user_query)
        self.repo.add_message(conversation_id, role="user", content=user_query, tokens=tokens)

        # 2. Workspace context snapshot (file tree)
        workspace_path = self.config.get("workspace_root", ".")
        tree_summary = self.bridge.render_tree(workspace_path, max_depth=3)

        # ------------------ PLANNING MODE ------------------
        if self.mode == AgentMode.PLANNING:
            emit("plan_started", {"query": user_query})
            plan = self.planner.generate_plan(user_query, conversation_id, workspace_context=tree_summary)
            emit("plan_generated", plan)

            response_text = (
                f"{plan['content']}\n\n"
                f"> **[Planning Mode]** Implementation plan generated and saved. "
                f"You can review or edit this plan. Coding tools are paused in Planning Mode."
            )
            self.repo.add_message(
                conversation_id,
                role="assistant",
                content=response_text,
                tokens=self.bridge.count_tokens(response_text),
            )
            emit("complete", {"text": response_text, "plan": plan})
            return response_text

        # ------------------ PLANNING + EXECUTION MODE ------------------
        elif self.mode == AgentMode.PLANNING_EXECUTION:
            # If no approved plan provided yet, generate and emit plan first
            latest_plan = self.repo.get_latest_plan(conversation_id)
            if not existing_plan_content and (not latest_plan or latest_plan.get("status") != "approved"):
                emit("plan_started", {"query": user_query})
                plan = self.planner.generate_plan(user_query, conversation_id, workspace_context=tree_summary)
                emit("plan_generated", plan)
                response_text = (
                    f"{plan['content']}\n\n"
                    f"> **[Planning Phase]** Implementation plan generated. "
                    f"Please review or edit the plan above. Once approved, execution will begin automatically."
                )
                self.repo.add_message(
                    conversation_id,
                    role="assistant",
                    content=response_text,
                    tokens=self.bridge.count_tokens(response_text),
                )
                emit("waiting_plan_approval", plan)
                return response_text

        # ------------------ EXECUTION (OR APPROVED PLAN EXECUTION) ------------------
        emit("execution_started", {"query": user_query})

        # Load conversation messages from SQLite
        all_db_msgs = self.repo.get_messages(conversation_id)
        llm_messages = [{"role": "system", "content": AGENT_SYSTEM_PROMPT}]

        if existing_plan_content:
            llm_messages.append({
                "role": "system",
                "content": f"The user approved the following Implementation Plan. Execute it systematically:\n{existing_plan_content}",
            })

        for m in all_db_msgs:
            llm_messages.append({"role": m["role"], "content": m["content"]})

        tool_schemas = self.tools.get_schemas()
        max_iterations = int(self.config.get("max_iterations", 25))
        max_context = int(self.config.get("context_size", 16384))

        iteration = 0
        final_answer = ""

        while iteration < max_iterations:
            iteration += 1

            # Check context budget
            total_prompt_tokens = sum(self.bridge.count_tokens(m.get("content", "")) for m in llm_messages)
            if total_prompt_tokens > (max_context - 2000) and len(llm_messages) > 4:
                # Prune middle messages to preserve memory
                llm_messages = [llm_messages[0]] + llm_messages[-4:]

            emit("thinking", {"iteration": iteration})

            response = self.llm.generate(llm_messages, tools=tool_schemas, temperature=0.2)

            if response.thoughts:
                emit("thought", response.thoughts)

            # Check if tools were called
            if not response.tool_calls:
                final_answer = response.content
                emit("token", final_answer)
                break

            # Execute tool calls
            for tc in response.tool_calls:
                emit("tool_call", {"id": tc.id, "name": tc.name, "arguments": tc.arguments})

                tool = self.tools.get(tc.name)
                start_t = time.time()
                tool_output_str = ""
                success = False

                if not tool:
                    tool_output_str = f"Error: Tool '{tc.name}' not found."
                else:
                    # Permission check
                    perm_mode = self.config.get("permission_mode", "permissions")
                    allowed = self.perm_mgr.should_execute(
                        tool_name=tc.name,
                        action_details=str(tc.arguments),
                        permission_mode=perm_mode,
                        conversation_id=conversation_id,
                    )

                    if not allowed:
                        tool_output_str = f"Error: Action denied by user permission policy."
                    else:
                        try:
                            res: ToolResult = tool.execute(**tc.arguments)
                            success = res.success
                            tool_output_str = res.output if success else (res.error or "Tool execution failed.")
                        except Exception as e:
                            tool_output_str = f"Exception executing tool: {str(e)}"

                duration_ms = int((time.time() - start_t) * 1000)

                # Log tool execution to SQLite
                self.repo.log_tool_run(
                    tool_name=tc.name,
                    input_data=tc.arguments,
                    output_data=tool_output_str,
                    conversation_id=conversation_id,
                    risk_level=getattr(tool, "risk_level", "Safe") if tool else "Safe",
                    approved=True,
                    duration_ms=duration_ms,
                )

                emit("tool_result", {
                    "id": tc.id,
                    "name": tc.name,
                    "success": success,
                    "output": tool_output_str,
                    "duration_ms": duration_ms,
                })

                # Append assistant tool call and tool response to message history
                llm_messages.append({
                    "role": "assistant",
                    "content": response.content or f"Calling tool {tc.name}",
                })
                llm_messages.append({
                    "role": "user",
                    "content": f"[Tool Result for {tc.name}]:\n{tool_output_str}",
                })

        # Save assistant's final response to SQLite
        if not final_answer:
            final_answer = "Completed all task operations."

        self.repo.add_message(
            conversation_id,
            role="assistant",
            content=final_answer,
            tokens=self.bridge.count_tokens(final_answer),
        )
        emit("complete", {"text": final_answer})
        return final_answer
