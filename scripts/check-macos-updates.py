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


def driver(source):
    # Only the throwaway build gets this input adapter. Exercise the same
    # actions as the menu and settings page, without requiring Accessibility.
    # Keep Cargo dependencies in the runner's cache across trial builds.
    target = trial.REPO / "target"
    target.mkdir(exist_ok=True)
    (source.parent / "cargo-target").symlink_to(target, target_is_directory=True)
    trial.replace_once(source / "crates/daemon/src/desktop/macos/desktop.m",
                       "    return NSApp.isActive && window_for(view).isKeyWindow;", """
    static NSTimeInterval nextLog;
    if (NSProcessInfo.processInfo.systemUptime > nextLog) {
        nextLog = NSProcessInfo.processInfo.systemUptime + 1;
        NSWindow *w = window_for(view);
        NSLog(@"Regression focus pid=%d foreground=%d active=%d key=%d visible=%d policy=%ld",
            getpid(), NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier,
            NSApp.isActive, w.isKeyWindow, w.isVisible, (long)NSApp.activationPolicy);
    }
    return NSApp.isActive && window_for(view).isKeyWindow;""")
    trial.replace_once(source / "crates/daemon/src/desktop.rs", "        ui.tick();", '''
        ui.tick();
        let control = std::path::Path::new(std::env!("HOME"))
            .join("Library/Application Support/RookieClip Identity Trial 2/ci-request");
        if let Ok(command) = std::fs::read_to_string(&control) {
            match command.as_str() {
                "reader" if ui.capture_ready.load(Ordering::Acquire) => (),
                "idle" if updater.as_ref().is_some_and(|u| u.status().can_check()) => (),
                "check" => ui.action(UiAction::CheckUpdate),
                "settings" => ui.tray_command(workspace::TrayCommand::Settings),
                "close" => ui.action(UiAction::Close(HISTORY)),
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
            time.sleep(1)
        command("settings")
        try:
            command("active")
            time.sleep(0.5)
        finally:
            trial.run("/usr/sbin/screencapture", "-x", str(report / f"settings-{attempt}.png"))
    command("close")
    print("PASS upgrade, migration, rollback, history and settings activation")


def main():
    if (sys.platform != "darwin" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("TRIAL_RUNNER") != "github-hosted" or os.getenv("ROOKIECLIP_DB_PATH")):
        raise RuntimeError("Requires a disposable GitHub-hosted Mac")
    if any(path.exists() for path in (support, launcher, helper, output)):
        raise RuntimeError("Refusing to touch an existing trial")
    report.mkdir(parents=True, exist_ok=True)
    trial.prepare(output, port, True, driver)
    launcher.parent.mkdir(exist_ok=True)
    handler = partial(trial.FeedHandler, directory=str(output / "feed"))
    with trial.ThreadingHTTPServer(("127.0.0.1", port), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(json.loads((output / "trial.json").read_text()))
        finally:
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
