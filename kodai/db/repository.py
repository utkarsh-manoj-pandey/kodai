import json
import uuid
from typing import Any, Dict, List, Optional
from datetime import datetime
from .connection import get_db

class Repository:
    def __init__(self, db_path: Optional[str] = None):
        self.db = get_db(db_path)

    # ------------------ SETTINGS ------------------
    def get_setting(self, key: str, default: Any = None) -> Any:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute("SELECT value FROM settings WHERE key = ?", (key,))
            row = cursor.fetchone()
            if row:
                try:
                    return json.loads(row["value"])
                except Exception:
                    return row["value"]
            return default

    def set_setting(self, key: str, value: Any, category: str = "general"):
        serialized = json.dumps(value) if not isinstance(value, str) else value
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO settings (key, value, category, updated_at)
                VALUES (?, ?, ?, CURRENT_TIMESTAMP)
                ON CONFLICT(key) DO UPDATE SET
                    value = excluded.value,
                    category = excluded.category,
                    updated_at = CURRENT_TIMESTAMP
                """,
                (key, serialized, category),
            )
            conn.commit()

    def get_all_settings(self) -> Dict[str, Any]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute("SELECT key, value FROM settings")
            rows = cursor.fetchall()
            results = {}
            for r in rows:
                try:
                    results[r["key"]] = json.loads(r["value"])
                except Exception:
                    results[r["key"]] = r["value"]
            return results

    # ------------------ CONVERSATIONS ------------------
    def create_conversation(
        self,
        title: str = "New Session",
        agent_mode: str = "planning_execution",
        permission_mode: str = "permissions",
        model: Optional[str] = None,
        provider: Optional[str] = None,
        workspace_path: Optional[str] = None,
    ) -> str:
        cid = str(uuid.uuid4())
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO conversations (id, title, agent_mode, permission_mode, model, provider, workspace_path)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                """,
                (cid, title, agent_mode, permission_mode, model, provider, workspace_path),
            )
            conn.commit()
        return cid

    def get_conversation(self, cid: str) -> Optional[Dict[str, Any]]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute("SELECT * FROM conversations WHERE id = ?", (cid,))
            row = cursor.fetchone()
            return dict(row) if row else None

    def list_conversations(self, limit: int = 50) -> List[Dict[str, Any]]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute(
                "SELECT * FROM conversations ORDER BY updated_at DESC LIMIT ?", (limit,)
            )
            return [dict(r) for r in cursor.fetchall()]

    def update_conversation(self, cid: str, **kwargs):
        if not kwargs:
            return
        fields = [f"{k} = ?" for k in kwargs.keys()]
        values = list(kwargs.values()) + [cid]
        with self.db.get_connection() as conn:
            conn.execute(
                f"UPDATE conversations SET {', '.join(fields)}, updated_at = CURRENT_TIMESTAMP WHERE id = ?",
                values,
            )
            conn.commit()

    def delete_conversation(self, cid: str):
        with self.db.get_connection() as conn:
            conn.execute("DELETE FROM conversations WHERE id = ?", (cid,))
            conn.commit()

    # ------------------ MESSAGES ------------------
    def add_message(
        self,
        conversation_id: str,
        role: str,
        content: str,
        thoughts: Optional[str] = None,
        tokens: int = 0,
    ) -> str:
        mid = str(uuid.uuid4())
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO messages (id, conversation_id, role, content, thoughts, tokens)
                VALUES (?, ?, ?, ?, ?, ?)
                """,
                (mid, conversation_id, role, content, thoughts, tokens),
            )
            conn.execute(
                "UPDATE conversations SET updated_at = CURRENT_TIMESTAMP WHERE id = ?",
                (conversation_id,),
            )
            conn.commit()
        return mid

    def get_messages(self, conversation_id: str) -> List[Dict[str, Any]]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute(
                "SELECT * FROM messages WHERE conversation_id = ? ORDER BY created_at ASC",
                (conversation_id,),
            )
            return [dict(r) for r in cursor.fetchall()]

    # ------------------ PLANS & STEPS ------------------
    def save_plan(
        self,
        conversation_id: str,
        title: str,
        content: str,
        status: str = "draft",
    ) -> str:
        pid = str(uuid.uuid4())
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO plans (id, conversation_id, title, content, status)
                VALUES (?, ?, ?, ?, ?)
                """,
                (pid, conversation_id, title, content, status),
            )
            conn.commit()
        return pid

    def update_plan(self, plan_id: str, content: Optional[str] = None, status: Optional[str] = None):
        fields = []
        vals = []
        if content is not None:
            fields.append("content = ?")
            vals.append(content)
        if status is not None:
            fields.append("status = ?")
            vals.append(status)
            if status == "approved":
                fields.append("approved_at = CURRENT_TIMESTAMP")
        if not fields:
            return
        vals.append(plan_id)
        with self.db.get_connection() as conn:
            conn.execute(
                f"UPDATE plans SET {', '.join(fields)} WHERE id = ?",
                vals,
            )
            conn.commit()

    def get_latest_plan(self, conversation_id: str) -> Optional[Dict[str, Any]]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute(
                "SELECT * FROM plans WHERE conversation_id = ? ORDER BY created_at DESC LIMIT 1",
                (conversation_id,),
            )
            row = cursor.fetchone()
            if not row:
                return None
            plan = dict(row)
            cursor.execute(
                "SELECT * FROM plan_steps WHERE plan_id = ? ORDER BY step_num ASC",
                (plan["id"],),
            )
            plan["steps"] = [dict(s) for s in cursor.fetchall()]
            return plan

    def save_plan_steps(self, plan_id: str, steps: List[Dict[str, Any]]):
        with self.db.get_connection() as conn:
            for s in steps:
                sid = str(uuid.uuid4())
                conn.execute(
                    """
                    INSERT INTO plan_steps (id, plan_id, step_num, title, description, status)
                    VALUES (?, ?, ?, ?, ?, ?)
                    """,
                    (
                        sid,
                        plan_id,
                        s.get("step_num", 1),
                        s.get("title", ""),
                        s.get("description", ""),
                        s.get("status", "pending"),
                    ),
                )
            conn.commit()

    def update_plan_step(self, step_id: str, status: str, result: Optional[str] = None):
        with self.db.get_connection() as conn:
            conn.execute(
                "UPDATE plan_steps SET status = ?, result = ? WHERE id = ?",
                (status, result, step_id),
            )
            conn.commit()

    # ------------------ TOOL RUNS ------------------
    def log_tool_run(
        self,
        tool_name: str,
        input_data: Any,
        output_data: Any,
        conversation_id: Optional[str] = None,
        risk_level: str = "Safe",
        approved: bool = True,
        duration_ms: int = 0,
    ) -> str:
        tid = str(uuid.uuid4())
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO tool_runs (id, conversation_id, tool_name, input_json, output_json, risk_level, approved, duration_ms)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    tid,
                    conversation_id,
                    tool_name,
                    json.dumps(input_data) if not isinstance(input_data, str) else input_data,
                    json.dumps(output_data) if not isinstance(output_data, str) else output_data,
                    risk_level,
                    1 if approved else 0,
                    duration_ms,
                ),
            )
            conn.commit()
        return tid

    # ------------------ PERMISSIONS CACHE ------------------
    def is_permission_cached(self, pattern: str) -> Optional[str]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute(
                "SELECT action FROM permissions_cache WHERE command_pattern = ?",
                (pattern,),
            )
            row = cursor.fetchone()
            return row["action"] if row else None

    def cache_permission(self, pattern: str, action: str, scope: str = "always"):
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO permissions_cache (id, command_pattern, action, allowed_scope)
                VALUES (?, ?, ?, ?)
                ON CONFLICT(command_pattern) DO UPDATE SET
                    action = excluded.action,
                    allowed_scope = excluded.allowed_scope
                """,
                (str(uuid.uuid4()), pattern, action, scope),
            )
            conn.commit()

    # ------------------ FILE SNAPSHOTS & ROLLBACK ------------------
    def record_file_snapshot(
        self,
        file_path: str,
        before_content: str,
        after_content: str,
        diff_text: str,
        conversation_id: Optional[str] = None,
    ) -> str:
        sid = str(uuid.uuid4())
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO file_snapshots (id, conversation_id, file_path, before_content, after_content, diff_text)
                VALUES (?, ?, ?, ?, ?, ?)
                """,
                (sid, conversation_id, file_path, before_content, after_content, diff_text),
            )
            conn.commit()
        return sid

    def get_latest_snapshot(self, file_path: str) -> Optional[Dict[str, Any]]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute(
                "SELECT * FROM file_snapshots WHERE file_path = ? ORDER BY rowid DESC LIMIT 1",
                (file_path,),
            )
            row = cursor.fetchone()
            return dict(row) if row else None

    # ------------------ SEARCH CACHE ------------------
    def get_search_cache(self, query: str) -> Optional[List[Dict[str, Any]]]:
        with self.db.get_connection() as conn:
            cursor = conn.cursor()
            cursor.execute("SELECT results_json FROM search_cache WHERE query = ?", (query.strip(),))
            row = cursor.fetchone()
            if row:
                try:
                    return json.loads(row["results_json"])
                except Exception:
                    return None
            return None

    def set_search_cache(self, query: str, results: List[Dict[str, Any]]):
        with self.db.get_connection() as conn:
            conn.execute(
                """
                INSERT INTO search_cache (id, query, results_json)
                VALUES (?, ?, ?)
                ON CONFLICT(query) DO UPDATE SET
                    results_json = excluded.results_json,
                    created_at = CURRENT_TIMESTAMP
                """,
                (str(uuid.uuid4()), query.strip(), json.dumps(results)),
            )
            conn.commit()
