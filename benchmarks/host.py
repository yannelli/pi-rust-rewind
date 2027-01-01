"""Run one real pi session against a scripted model on the loopback interface."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
from queue import Queue
import subprocess
from threading import Thread
from time import monotonic, perf_counter_ns


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        turn, answer = divmod(self.server.requests, 2)
        self.server.requests += 1
        if turn >= len(self.server.commands):
            self.send_error(400, "Unscripted model call")
            return
        if answer:
            delta = {"role": "assistant", "content": "Done."}
            finish = "stop"
        else:
            args = {"command": self.server.commands[turn]}
            call = {"index": 0, "id": f"edit_{turn}", "type": "function",
                    "function": {"name": "bash", "arguments": json.dumps(args)}}
            delta = {"role": "assistant", "tool_calls": [call]}
            finish = "tool_calls"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for data, reason in [(delta, None), ({}, finish)]:
            body = {"id": f"reply_{self.server.requests}", "model": "local", "created": 0,
                    "object": "chat.completion.chunk",
                    "choices": [{"index": 0, "delta": data, "finish_reason": reason}]}
            self.wfile.write(f"data: {json.dumps(body)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")


@contextmanager
def model():
    with HTTPServer(("127.0.0.1", 0), Model) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def install_native(package: Path, executable: Path):
    package.mkdir(exist_ok=True)
    command = {"command": str(executable), "args": ["rewind"]}
    manifest = {"name": "@pi-rust-extensions/rewind", "pi": {"native": [command]}}
    (package / "package.json").write_text(json.dumps(manifest))


def configure(agent: Path, port: int, native: Path | None):
    agent.mkdir(parents=True)
    settings = {"defaultProvider": "bench", "defaultModel": "local"}
    if native:
        package = agent / "package"
        install_native(package, native)
        settings["packages"] = [str(package)]
    (agent / "settings.json").write_text(json.dumps(settings))
    provider = {"baseUrl": f"http://127.0.0.1:{port}/v1", "api": "openai-completions",
                "apiKey": "local-only", "models": [{"id": "local", "contextWindow": 100_000,
                                                   "maxTokens": 4000}]}
    (agent / "models.json").write_text(json.dumps({"providers": {"bench": provider}}))


def read_lines(pipe, queue: Queue):
    for line in pipe:
        queue.put(line)
    queue.put(None)


class Host:
    def __init__(self, command, work, env):
        self.process = subprocess.Popen(command, cwd=work, env=env, text=True, encoding="utf-8",
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.messages = Queue()
        self.reader = Thread(target=read_lines, args=(self.process.stdout, self.messages), daemon=True)
        self.reader.start()

    def __enter__(self):
        return self

    def __exit__(self, kind, error, trace):
        self.process.stdin.close()
        try:
            status = self.process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise
        finally:
            self.reader.join(timeout=5)
            self.process.stdout.close()
        if status and not kind:
            raise RuntimeError(f"pi exited with status {status}")

    def send(self, message):
        print(json.dumps(message), file=self.process.stdin, flush=True)

    def request(self, message, *, interactive=False):
        self.send(message)
        deadline = monotonic() + 90
        while True:
            line = self.messages.get(timeout=max(0, deadline - monotonic()))
            if line is None:
                raise RuntimeError(f"pi exited before finishing {message}")
            event = json.loads(line)
            if (event.get("success") is False or event.get("isError") or event.get("aborted")
                    or event["type"] == "extension_error"
                    or (not interactive and event.get("method") in ("select", "confirm"))):
                raise RuntimeError(event)
            yield event

    def ready(self):
        for event in self.request({"type": "get_state", "id": "ready"}):
            if event.get("id") == "ready":
                if event["data"]["model"]["id"] != "local":
                    raise RuntimeError("Expected the local benchmark model")
                return Path(event["data"]["sessionFile"])

    def rewind(self, *choices: str):
        picks = list(choices)
        request = {"type": "prompt", "id": "rewind", "message": "/rewind"}
        for event in self.request(request, interactive=True):
            if event.get("id") == "rewind" and event["type"] == "response":
                if picks:
                    raise ValueError(f"Missing rewind choices: {picks}")
                return
            if event.get("method") not in ("select", "confirm"):
                continue
            reply = {"type": "extension_ui_response", "id": event["id"]}
            pick = picks.pop(0)
            if event["method"] == "confirm":
                if pick != "yes":
                    raise ValueError(f"Unexpected confirmation: {event}")
                reply["confirmed"] = True
            else:
                matches = [option for option in event["options"] if option.startswith(pick)]
                if len(matches) != 1:
                    raise ValueError(f"No unique match for {pick}: {event}")
                reply["value"] = matches[0]
            self.send(reply)

    def edit(self, prompt: str) -> int:
        tools = []
        start = perf_counter_ns()
        for event in self.request({"type": "prompt", "id": prompt, "message": prompt}):
            if event["type"] == "tool_execution_end":
                tools.append(event["toolName"])
            if event["type"] == "agent_settled":
                elapsed = perf_counter_ns() - start
                if tools != ["bash"]:
                    raise RuntimeError(f"Expected one bash edit, got {tools}")
                return elapsed
