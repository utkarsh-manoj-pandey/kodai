from enum import Enum

class AgentMode(str, Enum):
    PLANNING = "planning"
    EXECUTION = "execution"
    PLANNING_EXECUTION = "planning_execution"

    @classmethod
    def from_str(cls, val: str) -> "AgentMode":
        v = val.lower().strip()
        if "plan" in v and "exec" in v:
            return cls.PLANNING_EXECUTION
        if "plan" in v:
            return cls.PLANNING
        return cls.EXECUTION
