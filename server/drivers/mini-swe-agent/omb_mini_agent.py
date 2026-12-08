import json
import os
import subprocess
import sys
from pathlib import Path

from minisweagent.agents.default import DefaultAgent
from minisweagent.exceptions import Submitted

SUBMIT_COMMAND = "echo COMPLETE_TASK_AND_SUBMIT_FINAL_OUTPUT"
GUARD_TIMEOUT_SECONDS = 10


def emit(event: dict) -> None:
    sys.stdout.write(json.dumps(event) + "\n")
    sys.stdout.flush()


def earlier_messages(trajectory: str) -> list[dict]:
    """The saved conversation after its system message. Submitting ends a run before that tool call gets its result, and
    a chat API refuses a tool call without one, so each unanswered call gets a result that says it ended the turn."""
    messages = [message for message in json.loads(Path(trajectory).read_text())["messages"][1:] if message.get("role") != "exit"]
    answered = {message.get("tool_call_id") for message in messages if message.get("role") == "tool"}
    result = []
    for message in messages:
        result.append(message)
        result.extend({"role": "tool", "tool_call_id": call.get("id"), "content": "This command ended your previous reply."}
                      for call in message.get("tool_calls") or [] if call.get("id") not in answered)
    return result


class OmbMiniAgent(DefaultAgent):
    """`mini -t <turn.json>`: the turn's system prompt, the person's message, the trajectory to continue and the
    guardrail command, written by OpenMyBot's mini-swe-agent driver. Prints its steps on stdout as JSON lines."""

    def run(self, task: str = "", **kwargs) -> dict:
        turn = json.loads(Path(task).read_text())
        self.guard = turn.get("guard")
        self.earlier = earlier_messages(turn["resume"]) if turn.get("resume") else []
        self.config.system_template = "{{ omb_system }}"
        self.config.instance_template = "{{ task }}"
        self.extra_template_vars["omb_system"] = turn["system"]
        try:
            result = super().run(turn["task"], **kwargs)
        except Exception as error:
            emit({"type": "exit", "status": type(error).__name__, "submission": "", "error": str(error)})
            raise
        emit({"type": "exit", "status": result.get("exit_status", ""), "submission": result.get("submission", "")})
        return result

    def add_messages(self, *messages: dict) -> list[dict]:
        if not self.messages and self.earlier:
            messages = (messages[0], *self.earlier, *messages[1:])
            self.earlier = []
        return super().add_messages(*messages)

    def query(self) -> dict:
        message = super().query()
        extra = message.get("extra", {})
        usage = (extra.get("response") or {}).get("usage") or {}
        emit({"type": "assistant", "text": message.get("content") or "", "cost": extra.get("cost", 0.0),
              "input_tokens": usage.get("prompt_tokens"), "output_tokens": usage.get("completion_tokens")})
        return message

    def refusal(self, command: str) -> str | None:
        if not self.guard:
            return None
        try:
            checked = subprocess.run(self.guard, shell=True, input=json.dumps({"event": "pre_bash", "command": command}),
                                     capture_output=True, text=True, timeout=GUARD_TIMEOUT_SECONDS)
        except (OSError, subprocess.SubprocessError) as error:
            return f"OpenMyBot could not check this command against the bot's guardrails: {error}"
        return None if checked.returncode == 0 else checked.stderr.strip() or "Blocked by the bot's guardrails."

    def execute_actions(self, message: dict) -> list[dict]:
        outputs = []
        for action in message.get("extra", {}).get("actions", []):
            shown = action["command"].strip() != SUBMIT_COMMAND
            if shown:
                emit({"type": "tool_start", "id": action.get("tool_call_id"), "command": action["command"]})
            refusal = self.refusal(action["command"])
            try:
                output = {"output": refusal, "returncode": -1, "exception_info": refusal} if refusal else self.env.execute(action)
            except Submitted:
                if shown:
                    emit({"type": "tool_end", "id": action.get("tool_call_id"), "returncode": 0, "output": ""})
                raise
            if shown:
                emit({"type": "tool_end", "id": action.get("tool_call_id"), "returncode": output["returncode"], "output": output["output"]})
            outputs.append(output)
        return self.add_messages(*self.model.format_observation_messages(message, outputs, self.get_template_vars()))

    def save(self, path: Path | None, *extra_dicts) -> dict:
        if not path:
            return super().save(path, *extra_dicts)
        partial = path.with_name(path.name + ".partial")
        data = super().save(partial, *extra_dicts)
        os.replace(partial, path)
        return data
