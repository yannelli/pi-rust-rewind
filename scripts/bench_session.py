"""Drive a rewind process over pi's native extension protocol."""

import json
import os
import subprocess
import sys
import time


class Session:
    """One pi session with its own process of the extension."""

    def __init__(self, command, root, work, name):
        self.work = work
        self.notices = []
        self.last_turn = "no turn"
        self.entries = []
        self.picks = []
        self.options = []
        self.next_id = 0
        self.agent = os.path.join(root, "agent")
        os.makedirs(self.agent, exist_ok=True)
        file = os.path.join(root, f"{name}.jsonl")
        open(file, "w").close()
        env = {key: value for key, value in os.environ.items() if not key.startswith("PI_")}
        env["HOME"] = env["USERPROFILE"] = os.path.join(root, "home")
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        encoding="utf-8", cwd=work, env=env)
        self.ctx = {"cwd": work, "mode": "rpc", "hasUI": True, "isProjectTrusted": True,
                    "sessionFile": file, "sessionId": name, "isIdle": True}
        init = self.call("initialize", {
            "protocolVersion": 1, "piVersion": "0.13.9", "cwd": work, "agentDir": self.agent,
            "extensionPath": "native:bench/rewind", "platform": sys.platform, "mode": "rpc",
            "hasUI": True, "flags": {}, "features": []})
        self.events = set(init["events"])
        self.send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
        self.event("session_start", {"reason": "startup"})

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, traceback):
        if exc_type is None:
            self.event("session_shutdown", {"reason": "quit"})
            self.call("shutdown", {})
        else:
            self.process.kill()
        self.process.communicate(timeout=30)
        if exc_type is None and self.process.returncode:
            raise RuntimeError("extension failed during shutdown")

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def add(self, entry):
        parent = self.entries[-1]["id"] if self.entries else None
        self.entries.append({"id": f"e{len(self.entries)}", "parentId": parent, **entry})

    def serve(self, method, params):
        if method in ("session.getEntries", "session.getBranch"):
            return self.entries
        if method == "session.appendEntry":
            self.add({"type": "custom", **params})
        if method == "register.events":
            self.events.update(params["events"])
        if method == "ui.notify":
            self.notices.append(params["message"])
        if method in ("ctx.isIdle", "ui.confirm"):
            return True
        if method == "ui.select":
            self.options = params["options"]
            if self.picks:
                prefix = self.picks.pop(0)
                return next((option for option in self.options if option.startswith(prefix)), None)
        return None

    def call(self, method, params):
        self.next_id += 1
        me = self.next_id
        self.send({"jsonrpc": "2.0", "id": me, "method": method, "params": params})
        while True:
            message = json.loads(self.process.stdout.readline())
            if "method" in message:
                result = self.serve(message["method"], message.get("params") or {})
                if "id" in message:
                    self.send({"jsonrpc": "2.0", "id": message["id"], "result": result})
            elif message.get("id") == me:
                if "error" in message:
                    raise RuntimeError(message["error"])
                return message.get("result")

    def event(self, name, event):
        """Milliseconds that pi waits for the answer; 0 when the extension does not listen."""
        if name not in self.events:
            return 0.0
        start = time.perf_counter()
        self.call("event", {"name": name, "event": {"type": name, **event}, "ctx": self.ctx})
        return (time.perf_counter() - start) * 1000

    def prompt(self, text):
        message = {"role": "user", "content": text, "timestamp": time.time_ns() // 1_000_000}
        self.add({"type": "message", "message": message})

    def turn(self, tool="bash", think=0.0, change=None):
        """The waits before the tool runs and at the end of the run."""
        prompt = change or "x"
        before = self.event("input", {"text": prompt, "source": "rpc"})
        before += self.event("before_agent_start", {"prompt": prompt})
        before += self.event("agent_start", {})
        self.prompt(prompt)
        before += self.event("message_start", {"message": {"role": "assistant", "content": []}})
        time.sleep(think)
        call = {"toolName": tool, "toolCallId": "1", "input": {"command": "x"}}
        before += self.event("tool_call", call)
        if change:
            with open(f"{self.work}/{change}", "a") as file:
                file.write("changed\n")
        after = self.event("agent_end", {"messages": []})
        self.last_turn = f"{prompt}: tool {before:.1f} ms, end {after:.1f} ms"
        return before, after

    def rewind(self, *picks):
        self.picks = list(picks)
        self.options = []
        start = time.perf_counter()
        self.call("command.run", {"name": "rewind", "args": "", "ctx": self.ctx})
        elapsed = (time.perf_counter() - start) * 1000
        if self.picks:
            raise RuntimeError(f"missing /rewind dialog for {self.picks[0]}")
        return elapsed

    def check_saved(self, expected):
        saved = sum(entry.get("customType") in ("rewind-turn", "pi-checkpoint") for entry in self.entries)
        if saved < expected:
            detail = "; ".join(self.notices) or "no notice from rewind"
            raise RuntimeError(f"{self.ctx['sessionId']} ({self.last_turn}): "
                               f"only {saved} of {expected} checkpoints saved; {detail}")
