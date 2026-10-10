import os
import sys
from typing import Optional
from rich.console import Console
from rich.markdown import Markdown
from rich.panel import Panel
from rich.table import Table
from rich.syntax import Syntax
from rich.prompt import Prompt, Confirm

from .agent.modes import AgentMode
from .agent.orchestrator import AgentOrchestrator, AgentEvent
from .core.config import get_config
from .core.permissions import get_permission_manager, PermissionDecision
from .core.rust_bridge import get_rust_bridge
from .db.repository import Repository
from .llm.factory import get_llm_provider

console = Console()

class KodaiCLI:
    def __init__(self, conversation_id: Optional[str] = None):
        self.config = get_config()
        self.repo = Repository()
        self.bridge = get_rust_bridge()
        self.perm_mgr = get_permission_manager()

        # Connect terminal interactive permission handler
        self.perm_mgr.interactive_callback = self._handle_terminal_permission

        self.cid = conversation_id or self.repo.create_conversation(
            title="Terminal Session",
            agent_mode=self.config.get("agent_mode", "planning_execution"),
            permission_mode=self.config.get("permission_mode", "permissions"),
        )
        self.mode = AgentMode.from_str(self.config.get("agent_mode", "planning_execution"))

    def _handle_terminal_permission(self, tool_name: str, action_details: str, risk: str) -> str:
        color = "red" if risk == "Critical" else "yellow"
        console.print(f"\n[{color} bold]╔══════════════════════════════════════════════════════════╗[/{color} bold]")
        console.print(f"[{color} bold]║  SECURITY ALERT: {risk.upper()} ACTION DETECTED           ║[/{color} bold]")
        console.print(f"[{color} bold]╚══════════════════════════════════════════════════════════╝[/{color} bold]")
        console.print(f"[bold cyan]Tool:[/] {tool_name}")
        console.print(f"[bold cyan]Action Details:[/] {action_details[:300]}")
        console.print("\n[bold]Options:[/]")
        console.print("  [1] Allow this time (once)")
        console.print("  [2] Allow for this chat session")
        console.print("  [3] Always allow this pattern permanently")
        console.print("  [4] Deny action")

        choice = Prompt.ask("Your decision", choices=["1", "2", "3", "4"], default="1")
        if choice == "1":
            return PermissionDecision.ALLOW_ONCE
        elif choice == "2":
            return PermissionDecision.ALLOW_CHAT
        elif choice == "3":
            return PermissionDecision.ALWAYS_ALLOW
        else:
            return PermissionDecision.DENY

    def print_banner(self):
        banner_text = (
            "[bold cyan]  _  __          _       _ [/bold cyan]\n"
            "[bold cyan] | |/ /___    __| | __ _(_)[/bold cyan]   [bold white]KODAI AI CODING AGENT[/bold white]\n"
            "[bold cyan] | ' // _ \\  / _` |/ _` | |[/bold cyan]   [green]Python + Rust Native Engine[/green]\n"
            "[bold cyan] | . \\ (_) || (_| | (_| | |[/bold cyan]   [dim]Low RAM • Multi-LLM • Sandboxed[/dim]\n"
            "[bold cyan] |_|\\_\\___/  \\__,_|\\__,_|_|[/bold cyan]\n"
        )
        console.print(banner_text)
        mode_str = f"[bold green]{self.mode.value}[/bold green]"
        perm_str = f"[bold yellow]{self.config.get('permission_mode')}[/bold yellow]"
        llm_type = self.config.get('active_llm_type')
        model = self.config.get('local_llm_model') if llm_type == 'local' else self.config.get('cloud_llm_model')

        status_table = Table.grid(padding=1)
        status_table.add_row("[bold]Mode:[/] " + mode_str, "[bold]Permissions:[/] " + perm_str)
        status_table.add_row("[bold]Active LLM:[/] " + f"[cyan]{llm_type.upper()}[/] ({model})", "[bold]Workspace:[/] " + f"[dim]{os.getcwd()}[/dim]")
        console.print(Panel(status_table, title="[bold]Session Status[/bold]", border_style="cyan"))
        console.print("[dim]Commands: /mode, /settings, /model, /plan, /tools, /diff, /clear, /exit[/dim]\n")

    def run_interactive(self):
        self.print_banner()

        while True:
            try:
                user_input = Prompt.ask("\n[bold cyan]kodai[/bold cyan] >")
                if not user_input.strip():
                    continue

                if user_input.startswith("/"):
                    if not self._handle_slash_command(user_input.strip()):
                        break
                    continue

                self.execute_turn(user_input)
            except (KeyboardInterrupt, EOFError):
                console.print("\n[yellow]Exiting Kodai CLI. Goodbye![/yellow]")
                break

    def execute_turn(self, query: str):
        llm = get_llm_provider()
        orchestrator = AgentOrchestrator(llm=llm, repo=self.repo, mode=self.mode)

        waiting_plan = None

        def on_event(ev: AgentEvent):
            nonlocal waiting_plan
            if ev.type == "thinking":
                console.print(f"[dim]• Step {ev.data.get('iteration')} thinking...[/dim]")
            elif ev.type == "tool_call":
                console.print(f"[bold magenta]⚡ Tool Call:[/] [cyan]{ev.data['name']}[/cyan] [dim]{str(ev.data['arguments'])[:150]}[/dim]")
            elif ev.type == "tool_result":
                status = "[green]✓ Success[/green]" if ev.data['success'] else "[red]✗ Failed[/red]"
                console.print(f"  {status} ({ev.data.get('duration_ms')}ms)")
                if not ev.data['success']:
                    console.print(f"  [red]{ev.data.get('output')[:300]}[/red]")
            elif ev.type == "plan_generated":
                console.print("\n" + "=" * 60)
                console.print(Markdown(ev.data["content"]))
                console.print("=" * 60 + "\n")
            elif ev.type == "waiting_plan_approval":
                waiting_plan = ev.data

        with console.status("[cyan]Processing query...", spinner="dots"):
            response = orchestrator.run(query, self.cid, on_event=on_event)

        # If in Planning + Execution mode and waiting for user plan approval
        if waiting_plan:
            console.print("\n[bold yellow]═══ PLAN REVIEW & EDIT ═══[/bold yellow]")
            console.print("Options: [1] Approve & Execute  [2] Edit Plan  [3] Reject/Cancel")
            choice = Prompt.ask("Select an option", choices=["1", "2", "3"], default="1")

            if choice == "1":
                self.repo.update_plan(waiting_plan["id"], status="approved")
                console.print("[green]Plan approved! Commencing execution...[/green]\n")
                # Trigger execution with approved plan
                exec_orchestrator = AgentOrchestrator(llm=llm, repo=self.repo, mode=AgentMode.EXECUTION)
                with console.status("[cyan]Executing plan steps...", spinner="dots"):
                    exec_orchestrator.run(
                        user_query=f"Execute the approved plan:\n{waiting_plan['content']}",
                        conversation_id=self.cid,
                        on_event=on_event,
                        existing_plan_content=waiting_plan["content"],
                    )
            elif choice == "2":
                console.print("[cyan]Enter instructions or additions to modify the plan:[/cyan]")
                edit_notes = Prompt.ask("Edit instructions")
                # Re-generate plan incorporating user edit notes
                replan_query = f"{query}\n\nPlease revise the plan according to these user edits:\n{edit_notes}"
                self.execute_turn(replan_query)
            else:
                console.print("[yellow]Plan cancelled by user.[/yellow]")

        elif self.mode != AgentMode.PLANNING:
            console.print("\n[bold green]Response:[/bold green]")
            console.print(Markdown(response))

    def _handle_slash_command(self, cmd: str) -> bool:
        parts = cmd.split(maxsplit=1)
        sub = parts[0].lower()
        arg = parts[1] if len(parts) > 1 else ""

        if sub in ["/exit", "/quit", "/q"]:
            return False

        elif sub == "/mode":
            if arg in ["planning", "execution", "planning_execution"]:
                self.mode = AgentMode.from_str(arg)
                self.config.set("agent_mode", self.mode.value)
                console.print(f"[green]Agent mode updated to: {self.mode.value}[/green]")
            else:
                console.print(f"Current mode: [cyan]{self.mode.value}[/cyan]")
                console.print("Usage: /mode [planning | execution | planning_execution]")

        elif sub == "/model":
            if arg:
                if arg in ["local", "cloud"]:
                    self.config.set("active_llm_type", arg)
                    console.print(f"[green]Active LLM type set to: {arg}[/green]")
                else:
                    self.config.set("local_llm_model" if self.config.get("active_llm_type") == "local" else "cloud_llm_model", arg)
                    console.print(f"[green]Model updated to: {arg}[/green]")
            else:
                llm_t = self.config.get("active_llm_type")
                m = self.config.get("local_llm_model") if llm_t == "local" else self.config.get("cloud_llm_model")
                console.print(f"Active LLM: [cyan]{llm_t}[/cyan] | Model: [cyan]{m}[/cyan]")
                console.print("Usage: /model [local | cloud | <model_name>]")

        elif sub == "/settings":
            self._interactive_settings()

        elif sub == "/tools":
            from .tools import get_default_registry
            registry = get_default_registry()
            table = Table(title="Registered Tools", border_style="cyan")
            table.add_column("Name", style="bold cyan")
            table.add_column("Risk Level", style="yellow")
            table.add_column("Description")
            for t in registry.list_tools():
                table.add_row(t.name, getattr(t, "risk_level", "Safe"), t.description)
            console.print(table)

        elif sub == "/diff":
            from .tools.git_tools import GitDiffTool
            diff = GitDiffTool().execute()
            if diff.output:
                console.print(Syntax(diff.output, "diff", theme="monokai", line_numbers=True))
            else:
                console.print("[dim]No diffs found.[/dim]")

        elif sub == "/clear":
            self.cid = self.repo.create_conversation("Terminal Session")
            console.print("[green]Session cleared. Started new conversation.[/green]")

        elif sub == "/history":
            convs = self.repo.list_conversations(10)
            table = Table(title="Recent Conversations", border_style="cyan")
            table.add_column("ID", style="dim")
            table.add_column("Title", style="bold")
            table.add_column("Mode")
            table.add_column("Created")
            for c in convs:
                table.add_row(c["id"][:8], c["title"], c["agent_mode"], str(c["created_at"]))
            console.print(table)

        elif sub == "/plan":
            plan = self.repo.get_latest_plan(self.cid)
            if plan:
                console.print(Markdown(plan["content"]))
            else:
                console.print("[yellow]No plan generated in this session yet.[/yellow]")

        else:
            console.print(f"[red]Unknown command: {sub}[/red]. Type /mode, /settings, /model, /tools, /diff, /exit")

        return True

    def _interactive_settings(self):
        console.print("\n[bold cyan]═══ KODAI CONFIGURATION ═══[/bold cyan]")
        cfg = self.config.to_dict()
        for k, v in cfg.items():
            console.print(f"  [bold]{k}:[/bold] [yellow]{v}[/yellow]")
        console.print("\n[dim]To change a setting, type the key, or press enter to exit.[/dim]")
        key = Prompt.ask("Setting key", default="")
        if key in cfg:
            new_val = Prompt.ask(f"New value for {key}")
            self.config.set(key, new_val)
            console.print(f"[green]Updated {key} to: {new_val}[/green]")

def run_cli():
    cli = KodaiCLI()
    cli.run_interactive()
