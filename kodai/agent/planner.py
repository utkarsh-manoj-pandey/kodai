import json
import re
from typing import Any, Dict, List, Optional
from ..db.repository import Repository
from ..llm.base import BaseLLMProvider
from ..core.rust_bridge import get_rust_bridge

PLANNING_SYSTEM_PROMPT = """You are Kodai's Strategic Architect.
Your task is to produce an outstanding, highly detailed, surgical implementation plan and strategy ONLY related to coding for the user's request.
DO NOT execute any code or tools.

Your plan MUST follow this exact Markdown structure:

# Implementation Plan: [Feature/Task Title]

### 1. Architectural Strategy & Analysis
- Core concept and design patterns
- Component boundaries & dependencies

### 2. Files to Modify or Create
- `path/to/file1`: [Creation/Modification details]
- `path/to/file2`: [Creation/Modification details]

### 3. Step-by-Step Implementation Sequence
1. **Step 1: [Title]** - [Detailed description]
2. **Step 2: [Title]** - [Detailed description]
3. **Step 3: [Title]** - [Detailed description]
...

### 4. Edge Cases, Security & Resource Optimization
- Error handling, race conditions, memory limits
- Sandboxing & permissions awareness

### 5. Verification & Testing Strategy
- Commands or tests to validate the implementation
"""

class Planner:
    def __init__(self, llm: BaseLLMProvider, repo: Optional[Repository] = None):
        self.llm = llm
        self.repo = repo or Repository()
        self.bridge = get_rust_bridge()

    def generate_plan(
        self,
        user_query: str,
        conversation_id: str,
        workspace_context: str = "",
    ) -> Dict[str, Any]:
        prompt = f"""User Coding Objective:
{user_query}

Workspace Context:
{workspace_context}

Please generate an outstanding, comprehensive implementation plan and strategy following the specified structure."""

        messages = [
            {"role": "system", "content": PLANNING_SYSTEM_PROMPT},
            {"role": "user", "content": prompt},
        ]

        response = self.llm.generate(messages, temperature=0.3)
        plan_content = response.content

        # Extract title
        title = "Implementation Plan"
        first_line = plan_content.strip().split("\n")[0]
        if first_line.startswith("# Implementation Plan:"):
            title = first_line.replace("# Implementation Plan:", "").strip()
        elif first_line.startswith("#"):
            title = first_line.lstrip("#").strip()

        # Parse steps
        steps = self._extract_steps(plan_content)

        # Save to SQLite
        plan_id = self.repo.save_plan(
            conversation_id=conversation_id,
            title=title,
            content=plan_content,
            status="draft",
        )
        if steps:
            self.repo.save_plan_steps(plan_id, steps)

        return {
            "id": plan_id,
            "title": title,
            "content": plan_content,
            "steps": steps,
            "status": "draft",
        }

    def _extract_steps(self, content: str) -> List[Dict[str, Any]]:
        steps = []
        matches = re.findall(r"(\d+)\.\s+\*\*Step\s+\d+:\s*(.*?)\*\*\s*-\s*(.*?)(?=\n\d+\.|\n###|\Z)", content, re.DOTALL)
        if matches:
            for num, title, desc in matches:
                steps.append({
                    "step_num": int(num),
                    "title": title.strip(),
                    "description": desc.strip(),
                    "status": "pending",
                })
        else:
            # Fallback simple numbered lines
            simple = re.findall(r"^(\d+)\.\s+(.*)$", content, re.MULTILINE)
            for num, text in simple:
                steps.append({
                    "step_num": int(num),
                    "title": text.strip()[:60],
                    "description": text.strip(),
                    "status": "pending",
                })
        return steps

    def update_plan(self, plan_id: str, new_content: str, status: Optional[str] = None):
        self.repo.update_plan(plan_id, content=new_content, status=status)
