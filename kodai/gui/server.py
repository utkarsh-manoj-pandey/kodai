import asyncio
import json
import mimetypes
import os
import psutil
from pathlib import Path
from typing import Dict, Set
import websockets
try:
    from websockets.asyncio.server import ServerConnection as WebSocketServerProtocol
except ImportError:
    from websockets.server import WebSocketServerProtocol

from ..agent.modes import AgentMode
from ..agent.orchestrator import AgentOrchestrator, AgentEvent
from ..core.config import get_config
from ..core.permissions import get_permission_manager, PermissionDecision
from ..core.rust_bridge import get_rust_bridge
from ..db.repository import Repository
from ..llm.factory import get_llm_provider

STATIC_DIR = Path(__file__).parent / "static"

class KodaiWebServer:
    def __init__(self, host: str = "127.0.0.1", port: int = 7860):
        self.host = host
        self.port = port
        self.config = get_config()
        self.repo = Repository()
        self.bridge = get_rust_bridge()
        self.perm_mgr = get_permission_manager()

        self.active_websockets: Set[WebSocketServerProtocol] = set()
        self.pending_permissions: Dict[str, asyncio.Future] = {}

    def get_system_stats(self) -> dict:
        mem = psutil.virtual_memory()
        cpu = psutil.cpu_percent(interval=None)

        gpu_info = "N/A"
        try:
            import subprocess
            out = subprocess.check_output(
                ["nvidia-smi", "--query-gpu=name,memory.used,memory.total,utilization.gpu", "--format=csv,noheader,nounits"],
                text=True,
                stderr=subprocess.DEVNULL,
            )
            parts = [p.strip() for p in out.strip().split(",")]
            if len(parts) >= 4:
                gpu_info = f"{parts[0]}: {parts[1]}MB / {parts[2]}MB ({parts[3]}% util)"
        except Exception:
            pass

        return {
            "ram_used_mb": int(mem.used / (1024 * 1024)),
            "ram_total_mb": int(mem.total / (1024 * 1024)),
            "ram_percent": mem.percent,
            "cpu_percent": cpu,
            "gpu_info": gpu_info,
            "rust_engine_loaded": self.bridge._lib is not None,
        }

    async def _handle_http_request(self, path: str, request_headers):
        # Clean query string
        url_path = path.split("?")[0]
        if url_path == "/" or url_path == "":
            url_path = "/index.html"

        # API routes
        if url_path.startswith("/api/"):
            return await self._handle_api_route(url_path, path)

        # Static files
        safe_path = url_path.lstrip("/")
        file_path = STATIC_DIR / safe_path

        if file_path.exists() and file_path.is_file():
            content_type, _ = mimetypes.guess_type(str(file_path))
            content_type = content_type or "application/octet-stream"
            content = file_path.read_bytes()
            headers = [
                ("Content-Type", content_type),
                ("Content-Length", str(len(content))),
                ("Cache-Control", "no-cache"),
            ]
            return (200, headers, content)

        return (404, [("Content-Type", "text/plain")], b"404 Not Found")

    async def _handle_api_route(self, route: str, full_path: str):
        if route == "/api/status":
            stats = self.get_system_stats()
            body = json.dumps(stats).encode("utf-8")
            return (200, [("Content-Type", "application/json")], body)

        elif route == "/api/conversations":
            convs = self.repo.list_conversations(50)
            body = json.dumps(convs).encode("utf-8")
            return (200, [("Content-Type", "application/json")], body)

        elif route == "/api/settings":
            cfg = self.config.to_dict()
            body = json.dumps(cfg).encode("utf-8")
            return (200, [("Content-Type", "application/json")], body)

        elif route == "/api/workspace/tree":
            ws = self.config.get("workspace_root", str(Path.cwd()))
            tree = self.bridge.render_tree(ws, max_depth=4)
            body = json.dumps({"tree": tree, "root": ws}).encode("utf-8")
            return (200, [("Content-Type", "application/json")], body)

        return (404, [("Content-Type", "application/json")], b'{"error":"Not Found"}')

    async def _process_request(self, connection, request):
        if request.path.startswith("/ws"):
            return None  # Upgrade to WebSocket
        status, headers, body = await self._handle_http_request(request.path, request.headers)
        from websockets.http11 import Response
        from websockets.datastructures import Headers
        return Response(status, "OK" if status == 200 else "Not Found", Headers(headers), body)

    async def ws_handler(self, websocket: WebSocketServerProtocol):
        self.active_websockets.add(websocket)
        try:
            async for raw_message in websocket:
                try:
                    payload = json.loads(raw_message)
                    action = payload.get("action")
                    data = payload.get("data", {})

                    if action == "chat":
                        await self._handle_ws_chat(websocket, data)
                    elif action == "permission_response":
                        await self._handle_ws_permission_response(data)
                    elif action == "approve_plan":
                        await self._handle_ws_approve_plan(websocket, data)
                    elif action == "update_settings":
                        await self._handle_ws_update_settings(websocket, data)
                    elif action == "load_conversation":
                        await self._handle_ws_load_conversation(websocket, data)
                    elif action == "new_conversation":
                        cid = self.repo.create_conversation("New Session")
                        await websocket.send(json.dumps({"type": "conversation_created", "conversation_id": cid}))
                except Exception as e:
                    await websocket.send(json.dumps({"type": "error", "message": str(e)}))
        finally:
            self.active_websockets.discard(websocket)

    async def _handle_ws_chat(self, websocket: WebSocketServerProtocol, data: dict):
        query = data.get("query", "").strip()
        cid = data.get("conversation_id")
        if not cid:
            cid = self.repo.create_conversation("Chat Session")

        loop = asyncio.get_running_loop()

        # Connect GUI permission callback
        async def gui_permission_ask(tool_name: str, action_details: str, risk: str) -> str:
            req_id = str(os.urandom(6).hex())
            fut = loop.create_future()
            self.pending_permissions[req_id] = fut

            await websocket.send(json.dumps({
                "type": "permission_prompt",
                "request_id": req_id,
                "tool_name": tool_name,
                "action_details": action_details,
                "risk_level": risk,
            }))

            decision = await fut
            return decision

        def sync_permission_callback(tool_name: str, action_details: str, risk: str) -> str:
            fut = asyncio.run_coroutine_threadsafe(gui_permission_ask(tool_name, action_details, risk), loop)
            return fut.result()

        self.perm_mgr.interactive_callback = sync_permission_callback

        def on_event(event: AgentEvent):
            msg = json.dumps({"type": event.type, "data": event.data})
            asyncio.run_coroutine_threadsafe(websocket.send(msg), loop)

        llm = get_llm_provider()
        mode_str = data.get("mode", self.config.get("agent_mode", "planning_execution"))
        mode = AgentMode.from_str(mode_str)

        orchestrator = AgentOrchestrator(llm=llm, repo=self.repo, mode=mode)

        # Run orchestrator in executor thread so async loop isn't blocked
        await loop.run_in_executor(None, orchestrator.run, query, cid, on_event)

    async def _handle_ws_permission_response(self, data: dict):
        req_id = data.get("request_id")
        decision = data.get("decision", PermissionDecision.DENY)
        if req_id in self.pending_permissions:
            fut = self.pending_permissions.pop(req_id)
            if not fut.done():
                fut.set_result(decision)

    async def _handle_ws_approve_plan(self, websocket: WebSocketServerProtocol, data: dict):
        plan_id = data.get("plan_id")
        cid = data.get("conversation_id")
        edited_content = data.get("content")

        if plan_id:
            self.repo.update_plan(plan_id, content=edited_content, status="approved")

        plan = self.repo.get_latest_plan(cid)
        plan_content = plan["content"] if plan else (edited_content or "")

        loop = asyncio.get_running_loop()
        llm = get_llm_provider()
        orchestrator = AgentOrchestrator(llm=llm, repo=self.repo, mode=AgentMode.EXECUTION)

        def on_event(event: AgentEvent):
            msg = json.dumps({"type": event.type, "data": event.data})
            asyncio.run_coroutine_threadsafe(websocket.send(msg), loop)

        await loop.run_in_executor(
            None,
            orchestrator.run,
            f"Execute the approved plan:\n{plan_content}",
            cid,
            on_event,
            plan_content,
        )

    async def _handle_ws_update_settings(self, websocket: WebSocketServerProtocol, data: dict):
        for k, v in data.items():
            self.config.set(k, v)
        await websocket.send(json.dumps({"type": "settings_updated", "settings": self.config.to_dict()}))

    async def _handle_ws_load_conversation(self, websocket: WebSocketServerProtocol, data: dict):
        cid = data.get("conversation_id")
        msgs = self.repo.get_messages(cid)
        plan = self.repo.get_latest_plan(cid)
        await websocket.send(json.dumps({
            "type": "conversation_loaded",
            "conversation_id": cid,
            "messages": msgs,
            "latest_plan": plan,
        }))

    async def start(self):
        server = await websockets.serve(
            self.ws_handler,
            self.host,
            self.port,
            process_request=self._process_request,
            max_size=20 * 1024 * 1024,
        )
        print(f"[*] Kodai Web GUI running at: http://{self.host}:{self.port}")
        await server.wait_closed()

def run_gui(host: str = "127.0.0.1", port: int = 7860):
    server = KodaiWebServer(host=host, port=port)
    try:
        asyncio.run(server.start())
    except KeyboardInterrupt:
        print("\n[*] Kodai Web GUI stopped.")

if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=7860)
    args = parser.parse_args()
    run_gui(host=args.host, port=args.port)
