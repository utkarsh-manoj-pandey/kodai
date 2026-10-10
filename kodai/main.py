import argparse
import sys
from typing import Optional
from .cli import KodaiCLI, run_cli
from .core.config import get_config
from .gui.server import run_gui
from .agent.modes import AgentMode

def main():
    parser = argparse.ArgumentParser(
        prog="kodai",
        description="Kodai — Low-RAM, Native Rust + Python Local AI Coding Agent",
    )
    subparsers = parser.add_subparsers(dest="subcommand", help="Subcommand to execute")

    # 1. CLI / Terminal subcommand
    cli_parser = subparsers.add_parser("cli", help="Start the interactive terminal session (default)")
    cli_parser.add_argument("--mode", choices=["planning", "execution", "planning_execution"], help="Agent mode")
    cli_parser.add_argument("--sandbox", choices=["permissions", "run_freely"], help="Sandbox permissions mode")
    cli_parser.add_argument("--model", type=str, help="Model name")
    cli_parser.add_argument("--llm", choices=["local", "cloud"], help="LLM engine type")

    # 2. GUI subcommand
    gui_parser = subparsers.add_parser("gui", help="Start the web GUI view")
    gui_parser.add_argument("--host", type=str, default="127.0.0.1", help="Host to bind GUI (default 127.0.0.1)")
    gui_parser.add_argument("--port", type=int, default=7860, help="Port to bind GUI (default 7860)")

    # 3. Single-shot run subcommand
    run_parser = subparsers.add_parser("run", help="Execute a single coding task or plan from CLI")
    run_parser.add_argument("query", type=str, help="Coding request or instruction")
    run_parser.add_argument("--mode", choices=["planning", "execution", "planning_execution"], default="planning_execution")
    run_parser.add_argument("--sandbox", choices=["permissions", "run_freely"], default="permissions")

    # 4. Settings subcommand
    settings_parser = subparsers.add_parser("settings", help="Inspect and update settings in terminal")

    args = parser.parse_args()
    config = get_config()

    if args.subcommand == "gui":
        print(f"[*] Starting Kodai Web GUI on http://{args.host}:{args.port}")
        run_gui(host=args.host, port=args.port)

    elif args.subcommand == "settings":
        cli = KodaiCLI()
        cli._interactive_settings()

    elif args.subcommand == "run":
        if args.mode:
            config.set("agent_mode", args.mode)
        if args.sandbox:
            config.set("permission_mode", args.sandbox)

        cli = KodaiCLI()
        cli.execute_turn(args.query)

    else:
        # Default: interactive CLI
        if hasattr(args, "mode") and args.mode:
            config.set("agent_mode", args.mode)
        if hasattr(args, "sandbox") and args.sandbox:
            config.set("permission_mode", args.sandbox)
        if hasattr(args, "model") and args.model:
            llm_t = args.llm or config.get("active_llm_type", "local")
            config.set("local_llm_model" if llm_t == "local" else "cloud_llm_model", args.model)
        if hasattr(args, "llm") and args.llm:
            config.set("active_llm_type", args.llm)

        run_cli()

if __name__ == "__main__":
    main()
