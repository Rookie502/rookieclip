"""Inspect and drive RookieClip's local Slint Viewer MCP session."""

import argparse
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import time
from urllib.error import URLError
from urllib.request import build_opener, ProxyHandler, Request


class Slint:
    def __init__(self, port):
        self.url = f"http://127.0.0.1:{port}/mcp"
        self.http = build_opener(ProxyHandler({}))
        self.window = self.call("list_windows")["windowHandles"][0]

    def call(self, name, **arguments):
        request = Request(
            self.url,
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": name, "arguments": arguments}}).encode(),
            {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"},
        )
        with self.http.open(request, timeout=10) as response:
            body = response.read().decode()
        if body.startswith("event:") or body.startswith("data:"):
            body = next(line[6:] for line in body.splitlines() if line.startswith("data: "))
        reply = json.loads(body)
        if "error" in reply:
            raise RuntimeError(reply["error"])
        result = reply["result"]
        entry = result["content"][0]
        if result.get("isError"):
            raise RuntimeError(entry)
        if entry["type"] == "image":
            return base64.b64decode(entry["data"])
        return json.loads(entry.get("text", "{}"))

    def tree(self):
        root = self.call("get_window_properties", windowHandle=self.window)["rootElementHandle"]
        return self.call("get_element_tree", elementHandle=root, maxElements=600)["elements"]

    def element(self, label, role):
        return next(node for node in self.tree()
                    if node.get("accessibleLabel") == label and node.get("accessibleRole") == role)

    def screenshot(self, destination):
        destination.parent.mkdir(parents=True, exist_ok=True)
        image = self.call("take_screenshot", windowHandle=self.window, imageMimeType="image/png")
        destination.write_bytes(image)


def verify(slint, folder):
    search = slint.element("搜索剪贴板历史", "TextInput")
    slint.call("click_element", elementHandle=search["handle"])
    slint.screenshot(folder / "history-before.png")
    for character in "联调 Clipboard":
        slint.call("dispatch_key_event", text=character, windowHandle=slint.window)
    slint.screenshot(folder / "history-input.png")
    if (folder / "history-before.png").read_bytes() == (folder / "history-input.png").read_bytes():
        raise AssertionError("typing did not change the screenshot")
    before = slint.tree()
    listing = next(node for node in before
                   if node.get("accessibleLabel") == "剪贴板条目")
    slint.call("scroll_element", elementHandle=listing["handle"], deltaY=-415.0)
    after = slint.tree()
    slint.screenshot(folder / "history-scrolled.png")
    def labels(tree):
        return [node.get("accessibleLabel") for node in tree if node.get("accessibleRole") == "ListItem"]

    if labels(before) == labels(after):
        raise AssertionError("scrolling did not change the history view")
    storage = slint.element("储存", "Button")
    slint.call("click_element", elementHandle=storage["handle"])
    slint.element("历史内容容量", "Text")
    slint.element("历史记录数量", "Text")
    slint.screenshot(folder / "storage-clicked.png")
    print("Verified mixed-language typing, list scrolling, navigation and two storage meters.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int)
    parser.add_argument("--viewer", type=Path, help="launch a Viewer for this invocation")
    parser.add_argument("--fixture", type=Path, help="preview data.json for the launched Viewer")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--tree", action="store_true")
    group.add_argument("--screenshot", type=Path)
    group.add_argument("--verify-history", type=Path)
    args = parser.parse_args()
    if args.viewer and not args.fixture:
        parser.error("--viewer requires --fixture")
    process = None
    try:
        port = args.port or 9315
        if args.viewer:
            if args.port is None:
                with socket.socket() as reservation:
                    reservation.bind(("127.0.0.1", 0))
                    port = reservation.getsockname()[1]
            fixture = args.fixture.resolve(strict=True)
            source = Path(__file__).resolve().parents[1] / "tools/ui/preview.slint"
            env = dict(os.environ, SLINT_MCP_PORT=str(port), SLINT_BACKEND="winit-software")
            process = subprocess.Popen(
                [str(args.viewer.resolve(strict=True)), "--edition", "1.19",
                 "--component", "PreviewManager", "--load-data", str(fixture), str(source)],
                env=env,
            )
        deadline = time.monotonic() + 10
        while True:
            try:
                slint = Slint(port)
                break
            except (URLError, IndexError):
                if process is None or process.poll() is not None or time.monotonic() >= deadline:
                    raise
                time.sleep(0.1)
        if args.tree:
            print(json.dumps(slint.tree(), ensure_ascii=False, indent=2))
        elif args.screenshot:
            slint.screenshot(args.screenshot)
        else:
            verify(slint, args.verify_history)
    finally:
        if process and process.poll() is None:
            process.terminate()
            process.wait(timeout=5)


if __name__ == "__main__":
    main()
