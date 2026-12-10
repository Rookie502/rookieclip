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


def click(slint, label, role="Button"):
    node = slint.element(label, role)
    slint.call("click_element", elementHandle=node["handle"])


def type_into(slint, label, text, before, after):
    click(slint, label, "TextInput")
    slint.screenshot(before)
    for character in text:
        slint.call("dispatch_key_event", text=character, windowHandle=slint.window)
    slint.screenshot(after)
    if before.read_bytes() == after.read_bytes():
        raise AssertionError("typing did not change the screenshot")


def navigate(slint, label):
    click(slint, label)
    nav = slint.element(label, "Button")
    heading = any(
        node.get("accessibleLabel") == label
        and any(kind.get("typeName") == "SectionTitle" for kind in node["typeNamesAndIds"])
        for node in slint.tree()
    )
    if not nav.get("accessibleChecked") or not heading:
        raise AssertionError(f"navigation did not activate page {label}")


def verify(slint, folder):
    type_into(slint, "搜索剪贴板历史", "联调 Clipboard",
              folder / "history-before.png", folder / "history-input.png")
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
    navigate(slint, "储存")
    slint.element("历史内容容量", "Text")
    slint.element("历史记录数量", "Text")
    slint.screenshot(folder / "storage-clicked.png")
    click(slint, "清空历史")
    slint.element("确认清理", "Button")
    slint.screenshot(folder / "storage-confirmation.png")
    click(slint, "取消")
    if any(node.get("accessibleLabel") == "确认清理" for node in slint.tree()):
        raise AssertionError("cancel did not dismiss the storage confirmation")

    navigate(slint, "同步")
    type_into(slint, "设备备注", " 联调",
              folder / "sync-before.png", folder / "sync-input.png")
    for label in ("常规", "隐私", "关于", "历史记录"):
        navigate(slint, label)
    print("Verified six pages, history scrolling, mixed-language input, and safe confirmation dismissal.")


def verify_quick(slint, folder):
    slint.element("剪贴板", "Text")
    slint.element("全部历史", "Button")
    type_into(slint, "搜索剪贴板历史", "季度 Review",
              folder / "quick-before.png", folder / "quick-input.png")
    print("Verified mixed-language input and quick-panel controls.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int)
    parser.add_argument("--viewer", type=Path, help="launch a Viewer for this invocation")
    parser.add_argument("--fixture", type=Path, help="preview data.json for the launched Viewer")
    parser.add_argument("--component", choices=("PreviewManager", "PreviewQuick"), default="PreviewManager")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--tree", action="store_true")
    group.add_argument("--screenshot", type=Path)
    group.add_argument("--verify-history", type=Path)
    group.add_argument("--verify-quick", type=Path)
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
            data = json.loads(fixture.read_text(encoding="utf-8-sig"))
            style = "cupertino" if data.get("preview-macos") else "fluent"
            source = Path(__file__).resolve().parents[1] / "tools/ui/preview.slint"
            env = dict(os.environ, SLINT_MCP_PORT=str(port), SLINT_BACKEND="winit-software")
            process = subprocess.Popen(
                [str(args.viewer.resolve(strict=True)), "--edition", "1.19", "--style", style,
                 "--component", args.component, "--load-data", str(fixture), str(source)],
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
        elif args.verify_history:
            verify(slint, args.verify_history)
        else:
            verify_quick(slint, args.verify_quick)
    finally:
        if process and process.poll() is None:
            process.terminate()
            process.wait(timeout=5)


if __name__ == "__main__":
    main()
