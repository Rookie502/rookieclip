"""Run the signed, loopback-only upgrade sequence on a disposable Mac runner."""

import importlib.util
import json
import os
from pathlib import Path
import plistlib
import signal
import sqlite3
import sys
import threading
import time
import zipfile
from functools import partial

spec = importlib.util.spec_from_file_location("trial", Path(__file__).with_name("test-macos-sparkle.py"))
trial = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trial)
trial.configure_identity()
scratch = Path(os.getenv("RUNNER_TEMP", "/tmp"))
report = scratch / "regression-report"
output = scratch / "regression-trial"
support = Path.home() / trial.DATA_DIR
runtime = support / "Desktop"
launcher = Path.home() / "Applications" / f"{trial.APP_NAME}.app"
desktop = runtime / launcher.name
helper = launcher.with_name(f"{trial.HOST_NAME}.app")
control = support / "ci-request"
port = 48779


def beta_launcher():
    # Use the shipped executable, re-sealed under the isolated trial bundle ID.
    archive = scratch / "beta13.zip"
    url = ("https://github.com/Rookie502/rookieclip/releases/download/v0.1.0-beta.13/"
           "rookieclip-v0.1.0-beta.13-macos-arm64.app.zip")
    trial.run("/usr/bin/curl", "-fsSL", "--retry", "3", "--max-time", "90", url, "-o", str(archive))
    if trial.file_digest(archive) != "7b4617f41259b5c3fc238f0061ff6b84c45d06656efe53546f9b1bcc27bf41ca":
        raise RuntimeError("Unexpected beta.13 archive")
    entry = scratch / "beta13-launcher"
    with zipfile.ZipFile(archive) as package:
        entry.write_bytes(package.read("RookieClip.app/Contents/Helpers/RookieClip Launcher.app/"
                                       "Contents/MacOS/rookieclip-launcher"))
    entry.chmod(0o755)
    print("Using verified beta.13 launcher executable", flush=True)
    return entry


def driver(source):
    # Only the throwaway build gets this input adapter. Exercise the same
    # actions as the menu and settings page, without requiring Accessibility.
    # Keep Cargo dependencies in the runner's cache across trial builds.
    target = trial.REPO / "target"
    target.mkdir(exist_ok=True)
    (source.parent / "cargo-target").symlink_to(target, target_is_directory=True)
    native = source / "crates/daemon/src/desktop/macos"
    with (native / "desktop.m").open("a") as out:
        out.write(Path(__file__).with_name("macos-regression-input.inc").read_text())
    # Exercise the real socket, caller identity, activation and clipboard
    # checks. Stop at the permission boundary instead of sending Cmd-V in CI.
    trial.package.PASTE_HOST_SOURCE = native / "paste_host.m"
    trial.replace_once(trial.package.PASTE_HOST_SOURCE, "    if (!AXIsProcessTrusted()) {", """
    NSString *receipt = [NSHomeDirectory() stringByAppendingPathComponent:
        @"Library/Application Support/RookieClip Identity Trial 2/ci-paste-target"];
    return [target.bundleIdentifier writeToFile:receipt atomically:YES encoding:NSUTF8StringEncoding error:NULL];
    if (!AXIsProcessTrusted()) {""")
    trial.replace_once(native / "desktop.m",
                       "    return owns_keyboard(window_for(view));", """
    static NSTimeInterval nextLog;
    if (NSProcessInfo.processInfo.systemUptime > nextLog) {
        nextLog = NSProcessInfo.processInfo.systemUptime + 1;
        NSWindow *w = window_for(view);
        NSLog(@"Regression focus pid=%d foreground=%d active=%d key=%d visible=%d policy=%ld",
            getpid(), NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier,
            NSApp.isActive, w.isKeyWindow, w.isVisible, (long)NSApp.activationPolicy);
    }
    return owns_keyboard(window_for(view));""")
    trial.replace_once(source / "crates/daemon/src/desktop.rs", "        ui.tick();", '''
        ui.tick();
        let control = std::path::Path::new(std::env!("HOME"))
            .join("Library/Application Support/RookieClip Identity Trial 2/ci-request");
        if let Ok(command) = std::fs::read_to_string(&control) {
            unsafe extern "C" { fn rc_trial_input(action: i32) -> bool; }
            let input = |action| unsafe { rc_trial_input(action) };
            let panel = &ui.panes[QUICK].view;
            match command.as_str() {
                "quit" => ui.tray_command(workspace::TrayCommand::Exit),
                "appkit-quit" if input(7) => (),
                "unexpected-zero" => {
                    std::fs::remove_file(control).unwrap();
                    std::process::exit(0)
                }
                "reader" if ui.capture_ready.load(Ordering::Acquire) => (),
                "idle" if updater.as_ref().is_some_and(|u| u.status().can_check()) => (),
                "check" => ui.action(UiAction::CheckUpdate),
                "settings" => ui.tray_command(workspace::TrayCommand::Settings),
                "textedit" if input(0) => (),
                "finder" if input(1) => (),
                "history-ready" if ui.recent.first().is_some_and(|r| r.content.text == "RookieClip recent item") => (),
                "hotkey" if input(0) && ui.hotkey_ready => ui.platform_event(workspace::Event::Hotkey),
                "panel" if panel.visible() && platform::is_active(panel.handle())
                    && ui.panes[QUICK].rows.len() >= 2 => (),
                "cmd-w" if input(3) => (),
                "red-close" if input(2) => (),
                "closed" if !ui.panes[HISTORY].view.visible() && ui.shell.has_tray() => (),
                "down" if input(4) => (),
                "up" if input(5) => (),
                "enter" if input(6) => (),
                "first" if panel.selection() == Some(0) => (),
                "second" if panel.selection() == Some(1) => (),
                "restored" if !panel.visible() && ui.restoring.is_none() && input(0) => (),
                "active" if ui.manager.get_section() == 2 &&
                    platform::is_active(ui.panes[HISTORY].view.handle()) => (),
                _ => return,
            }
            let _ = std::fs::remove_file(control);
        }''')


def wait(label, check, timeout=120):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = check()
        if result:
            print(f"PASS {label}: {result}", flush=True)
            return result
        time.sleep(0.25)
    raise TimeoutError(label)


def command(action):
    temp = control.with_suffix(".tmp")
    temp.write_text(action)
    temp.replace(control)
    wait(action, lambda: not control.exists(), 15)


def ready(number, old_pid):
    try:
        state = plistlib.loads((runtime / "ready.plist").read_bytes())
    except FileNotFoundError:
        return None
    if (state["build"] == trial.trial_build(number) and state["desktop"] != old_pid
            and not (runtime / "pending.plist").exists()
            and state["desktop"] == trial.app_pid(desktop)
            and state["host"] == trial.app_pid(launcher, "rookieclip-launcher")):
        return state


def publish(name):
    stage = output / "offer.tmp"
    stage.write_bytes((output / f"offer-{name}.xml").read_bytes())
    stage.replace(output / "feed/appcast.xml")


def captured(marker):
    path = support / "history.sqlite3"
    if path.exists():
        with sqlite3.connect(path.as_uri() + "?mode=ro", uri=True) as db:
            return db.execute("SELECT 1 FROM clips WHERE text=?", (marker,)).fetchone()


def exercise(config):
    trial.run("/usr/bin/ditto", "-x", "-k", str(output / "RookieClip-Sparkle-Trial-1.app.zip"), str(launcher.parent))
    trial.run("/usr/bin/ditto", "-x", "-k", str(output / trial.HOST_ARCHIVE), str(launcher.parent))
    publish(1)
    trial.ensure_host(helper)
    trial.run("/usr/bin/open", "-g", str(launcher), "--args", "--panel")
    child = wait("legacy desktop", lambda: trial.app_pid(launcher))
    wait("profile", lambda: (support / "history.sqlite3").exists())
    command("reader")
    marker = "RookieClip CI legacy baseline"
    trial.run("/usr/bin/pbcopy", input_text=marker)
    wait("legacy clipboard", lambda: captured(marker), 25)
    fixed = None
    for number in (2, 3, 4):
        command("idle")
        publish(number)
        command("check")
        state = wait(trial.trial_version(number), lambda: ready(number, child))
        child = state["desktop"]
        if number == 2 and plistlib.loads((launcher / "Contents/Info.plist").read_bytes())["CFBundleVersion"] != "1":
            raise RuntimeError("Expected the legacy launcher")
        if number == 3:
            template = desktop / "Contents/Helpers/RookieClip Launcher.app"
            def refreshed():
                return (plistlib.loads((launcher / "Contents/Info.plist").read_bytes())["CFBundleVersion"] == "2"
                        and trial.bundle_digest(launcher) == trial.bundle_digest(template))
            wait("signed launcher refreshed", refreshed, 20)
            trial.run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(launcher))
            command("quit")
            wait("explicit quit", lambda: not trial.running(desktop)
                 and not trial.app_pid(launcher, "rookieclip-launcher"), 15)
            trial.run("/usr/bin/open", "-g", "-n", str(launcher), "--args", "--panel")
            state = wait("new launcher active", lambda: ready(number, child))
            if state["host"] == fixed[0]:
                raise RuntimeError("Old launcher still running")
            child = state["desktop"]
            fixed = None
        actual = (state["host"], trial.bundle_digest(launcher))
        if fixed is None:
            fixed = actual
        if actual != fixed or helper.exists() or trial.bundle_digest(runtime / helper.name) != config["host_digest"]:
            raise RuntimeError("Fixed entry or migrated paste helper changed")
        if trial.installed_build(desktop, config["public_key"]) != number or not captured(marker):
            raise RuntimeError("Desktop build or history mismatch")
        trial.run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(desktop))
    command("idle")
    publish("failure")
    command("check")
    trial.probe_handoff(report, runtime, desktop, child)
    wait("rejected bad update", lambda: (runtime / "rejected").is_file()
         and (runtime / "rejected").read_text() == trial.trial_build(5))
    wait("stable restored", lambda: ready(4, child))
    trial.verify_recovery(report, runtime, desktop, launcher, fixed)
    if "历史已收录" not in (report / trial.RESULTS).read_text() or not captured(marker):
        raise RuntimeError("Handoff or baseline clipboard entry missing")
    for attempt in range(2):
        if attempt:
            trial.run("/usr/bin/open", "-a", "Finder")
            command("finder")
        command("settings")
        try:
            command("active")
            time.sleep(0.5)
        finally:
            trial.run("/usr/sbin/screencapture", "-x", str(report / f"settings-{attempt}.png"))
    command("cmd-w")
    command("closed")
    command("settings")
    command("active")
    command("red-close")
    command("closed")

    # The two most recent entries have a known order. Select the second
    # with the arrow keys and check both the clipboard and the helper's target.
    first, second = "RookieClip recent item", "RookieClip selected item"
    for text in (second, first):
        trial.run("/usr/bin/pbcopy", input_text=text)
        wait(text, lambda: captured(text))
    command("history-ready")
    document = output / "focus.txt"
    document.write_text("RookieClip keyboard test")
    trial.run("/usr/bin/open", "-a", "TextEdit", str(document))
    command("textedit")
    command("hotkey")
    command("panel")
    trial.run("/usr/sbin/screencapture", "-x", str(report / "quick.png"))
    for action in ("first", "down", "second", "up", "first", "down", "second", "enter", "restored"):
        command(action)
    if trial.run("/usr/bin/pbpaste", capture=True) != second:
        raise RuntimeError("Return did not copy the selected row")
    if (support / "ci-paste-target").read_text() != "com.apple.TextEdit":
        raise RuntimeError("The helper did not validate the original TextEdit target")
    print("PASS keyboard selection, TextEdit focus restoration and paste request (no AX injection)")
    # An exit status of zero without RcStop must still be treated as unexpected.
    pid = trial.app_pid(desktop)
    command("unexpected-zero")
    state = wait("unexpected exit recovered", lambda: ready(4, pid), 45)
    if state["host"] != fixed[0] or not captured(marker):
        raise RuntimeError("Recovery lost the host or clipboard history")
    command("reader")
    os.kill(state["desktop"], signal.SIGKILL)
    wait("retry budget exhausted", lambda: not trial.running(desktop)
         and not trial.app_pid(launcher, "rookieclip-launcher"), 15)
    trial.run("/usr/bin/open", "-g", "-n", str(launcher), "--args", "--panel")
    wait("reopen", lambda: ready(4, state["desktop"]))
    command("appkit-quit")
    wait("AppKit quit without restart", lambda: not trial.running(desktop)
         and not trial.app_pid(launcher, "rookieclip-launcher"), 15)
    events = (runtime / "lifecycle.log").read_text()
    if events.count("worker-retry-once") != 1 or "RcStop-appkit" not in events or "worker-retry-exhausted" not in events:
        raise RuntimeError("Unexpected exit diagnostics")
    print("PASS lifecycle diagnostics", flush=True)


def main():
    if (sys.platform != "darwin" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("TRIAL_RUNNER") != "github-hosted" or os.getenv("ROOKIECLIP_DB_PATH")):
        raise RuntimeError("Requires a disposable GitHub-hosted Mac")
    if any(path.exists() for path in (support, launcher, helper, output)):
        raise RuntimeError("Refusing to touch an existing trial")
    report.mkdir(parents=True, exist_ok=True)
    trial.prepare(output, port, True, driver, legacy_launcher=beta_launcher())
    launcher.parent.mkdir(exist_ok=True)
    handler = partial(trial.FeedHandler, directory=str(output / "feed"))
    with trial.ThreadingHTTPServer(("127.0.0.1", port), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(json.loads((output / "trial.json").read_text()))
        finally:
            if (runtime / "lifecycle.log").is_file():
                (report / "lifecycle.log").write_bytes((runtime / "lifecycle.log").read_bytes())
            server.shutdown()
            thread.join()
            for app, binary in [(desktop, trial.package.PACKAGE), (launcher, "rookieclip-launcher"),
                                (launcher, trial.package.PACKAGE), (helper, trial.HOST_BINARY),
                                (runtime / helper.name, trial.HOST_BINARY)]:
                pid = trial.app_pid(app, binary)
                if pid:
                    try:
                        os.kill(pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass


if __name__ == "__main__":
    main()
