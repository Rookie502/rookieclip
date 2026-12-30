"""Plan, assemble and verify a RookieClip release. Only publish writes to GitHub."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as XML
import zipfile


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mac = load("package-macos-release")
feeds = load("publish-update-feeds")
require = feeds.require
PACKAGE = "RookieClip.Program"
MANIFEST = "releases.win-preview.json"
ARTIFACT = Path("candidate")
ASSETS = ARTIFACT / "assets"
REPO = os.getenv("GITHUB_REPOSITORY", "")
WORKFLOW = ".github/workflows/prerelease.yml"


def run(*cmd, **kwargs):
    return subprocess.check_output(cmd, **kwargs).decode().strip()


def api(resource):
    return json.loads(run("gh", "api", f"repos/{REPO}/{resource}"))


def output(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as file:
        for key, value in values.items():
            print(f"{key}={value}", file=file)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def next_version(current, previous, stable_version="", windows_only=False):
    if windows_only:
        mac.sparkle_version(current)
        base, patch = current.rsplit(".", 1)
        require(current == previous and "-" not in current
                and stable_version == f"{base}.{int(patch) + 1}",
                "Windows patch must immediately follow the published stable version")
        mac.sparkle_version(stable_version)
        return stable_version
    if stable_version:
        mac.sparkle_version(stable_version)
        require("-" not in stable_version and current == previous
                and current.startswith(stable_version + "-rc."),
                "Stable release requires a Cargo version matching the latest published RC")
        mac.sparkle_version(current)
        return stable_version
    # An explicitly prepared higher pre-release takes precedence.
    require(int(mac.sparkle_version(current)) >= int(mac.sparkle_version(previous)),
            "Cargo is behind the published channel")
    if current != previous:
        require("-" in current, "Refusing to publish a stable version as pre-release")
        return current
    if "-" in current:
        stem, number = current.rsplit(".", 1)
        result = f"{stem}.{int(number) + 1}"
    else:
        stem, number = current.rsplit(".", 1)
        result = f"{stem}.{int(number) + 1}-beta.1"
    mac.sparkle_version(result)
    return result


def baseline(releases):
    available = []
    for release in releases:
        tag = release["tag_name"]
        if release["draft"] or not release["published_at"] or not tag.startswith("v"):
            continue
        try:
            build = int(mac.sparkle_version(tag[1:]))
        except ValueError:
            continue
        available.append((build, tag, release))
    require(available, "No published baseline")
    _, tag, release = max(available, key=lambda row: row[0])
    require(release["prerelease"] == ("-" in tag), "Baseline release type mismatch")
    previous = tag[1:]
    name = f"{PACKAGE}-{previous}-win-preview-full.nupkg"
    assets = {a["name"]: a for a in release["assets"] if a["state"] == "uploaded"}
    require(MANIFEST in assets and name in assets, "Missing Windows baseline")
    checksum = assets[name].get("digest") or ""
    require(re.fullmatch("sha256:[a-f0-9]{64}", checksum), "Missing GitHub baseline digest")
    return previous, checksum[7:]


def candidate(source, version, previous, windows_only=False):
    """Reproduce the same Git object on every runner, without changing any remote ref."""
    tag = "v" + version
    manifest = Path("Cargo.toml")
    current = tomllib.loads(manifest.read_text())["workspace"]["package"]["version"]
    stable = "-" not in version
    require(next_version(current, previous, version if stable else "", windows_only) == version, "Version plan changed")
    changes = {}
    if current != version:
        for file, count in (("Cargo.toml", 1), ("Cargo.lock", 2)):
            data = run_git_blob(source, file)
            pattern = (r'(?m)(^name = "rookieclip-(?:core|daemon)"\n)' if file.endswith("lock")
                       else r'(?m)(^\[workspace\.package\]\n)')
            updated, n = re.subn(pattern + 'version = "' + re.escape(current) + '"$',
                                 rf'\g<1>version = "{version}"', data)
            require(n == count, f"Unexpected package layout in {file}")
            changes[file] = updated
    notes = f"docs/releases/{tag}.md"
    if stable:
        require(Path(notes).is_file() and Path(notes).read_text(encoding="utf-8").strip(),
                "Prepare stable release notes before rehearsal")
    if not Path(notes).is_file():
        changes[notes] = (f"# RookieClip {tag}\n\n"
                          f"[查看自 v{previous} 以来的改动](https://github.com/{REPO}/compare/v{previous}...{tag})\n\n"
                          "已安装用户可通过应用内更新升级。首次安装请选择 Windows Setup.exe 或 Apple 芯片 Mac 的 arm64.dmg。\n")
    if not changes:
        return source
    with tempfile.TemporaryDirectory() as directory:
        stamp = run("git", "show", "-s", "--format=%ct", source) + " +0000"
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(directory) / "index"))
        for who in ("AUTHOR", "COMMITTER"):
            env.update({f"GIT_{who}_NAME": "github-actions[bot]",
                        f"GIT_{who}_EMAIL": "41898282+github-actions[bot]@users.noreply.github.com",
                        f"GIT_{who}_DATE": stamp})
        run("git", "read-tree", source, env=env)
        for file, data in changes.items():
            blob = run("git", "hash-object", "-w", "--stdin", input=data.encode())
            run("git", "update-index", "--add", "--cacheinfo", f"100644,{blob},{file}", env=env)
        tree = run("git", "write-tree", env=env)
        return run("git", "commit-tree", tree, "-p", source, "-m", f"Prepare RookieClip {tag}", env=env)


def run_git_blob(source, path):
    return subprocess.check_output(["git", "show", f"{source}:{path}"]).decode()


def plan():
    source = os.environ["GITHUB_SHA"]
    require(run("git", "rev-parse", "HEAD") == source, "Checkout mismatch")
    pages = json.loads(run("gh", "api", "--paginate", "--slurp", f"repos/{REPO}/releases?per_page=100"))
    releases = [r for page in pages for r in page]
    previous, sha = baseline(releases)
    current = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    windows_only = os.getenv("WINDOWS_ONLY") == "true"
    version = next_version(current, previous, os.getenv("STABLE_VERSION", ""), windows_only)
    preserved = None
    if windows_only:
        latest = api("releases/latest")
        require(latest["tag_name"] == "v" + previous, "Windows baseline must be Latest")
        preserved = next((a["digest"] for a in latest["assets"] if a["name"] == "appcast-arm64.xml"), None)
        require(preserved and re.fullmatch("sha256:[a-f0-9]{64}", preserved), "Missing stable Mac feed digest")
    tag = "v" + version
    require(not any(r["tag_name"] == tag for r in releases), "Release or draft already exists")
    require(not run("git", "ls-remote", "origin", f"refs/tags/{tag}"), "Tag already exists")
    return dict(repository=REPO, source=source, commit=candidate(source, version, previous, windows_only),
                preserved_mac_feed=preserved,
                previous=previous, baseline_sha256=sha, tag=tag, build="preserved" if windows_only else mac.sparkle_version(version),
                key=feeds.PUBLIC_KEY, profile="release", channel="win-preview")


def checkout(previous, version, expected):
    require(os.getenv("GITHUB_ACTIONS") == "true", "CI only")
    source = os.environ["GITHUB_SHA"]
    require(run("git", "rev-parse", "HEAD") == source, "Checkout mismatch")
    require(candidate(source, version, previous, os.getenv("WINDOWS_ONLY") == "true") == expected, "Candidate SHA mismatch")
    run("git", "switch", "--detach", expected)
    require(run("git", "rev-parse", "HEAD") == expected, "Wrong build source")


def artifact_name(data):
    key = hashlib.sha256(json.dumps(data, sort_keys=True).encode()).hexdigest()
    return "verified-prerelease-" + key


def reuse(data):
    endpoint = f"actions/runs?head_sha={data['source']}&status=success&per_page=100"
    for row in api(endpoint)["workflow_runs"]:
        if (row["head_sha"] != data["source"] or row["path"] != WORKFLOW
                or (row["head_repository"] or {}).get("full_name") != REPO or row["conclusion"] != "success"
                or row["event"] not in ("workflow_dispatch", "push")
                or row["head_branch"] not in ("main", "codex/prerelease-pipeline")):
            continue
        artifacts = api(f"actions/runs/{row['id']}/artifacts?per_page=100")["artifacts"]
        if any(a["name"] == artifact_name(data) and not a["expired"] for a in artifacts):
            return row["id"]
    return ""


def windows_assets(folder, data):
    version = data["tag"][1:]
    manifest = json.loads((folder / MANIFEST).read_text(encoding="utf-8-sig"))
    names = [MANIFEST, PACKAGE + "-win-preview-Setup.exe"]
    expected = {(data["previous"], "full"), (version, "full"), (version, "delta")}
    for entry in manifest["Assets"]:
        pair = entry["Version"], entry["Type"].lower()
        require(pair in expected, "Unexpected or duplicate Windows version")
        expected.remove(pair)
        name = f"{PACKAGE}-{pair[0]}-win-preview-{pair[1]}.nupkg"
        require(entry["FileName"] == name, "Windows filename disagreement")
        names.append(name)
    require(not expected, f"Missing Windows packages {expected}")
    return names


def layout(root, data, flat=False):
    tag = data["tag"]
    paths = {}

    def add(group, name, sidecar=False):
        folder = root if flat else root / ("rookieclip-" + group)
        paths[name] = folder / name
        if sidecar:
            paths[name + ".sha256"] = folder / (name + ".sha256")

    add("windows-x64-portable", f"rookieclip-{tag}-windows-x64.zip", True)
    group = "windows-x64-installer"
    for name in windows_assets(root if flat else root / ("rookieclip-" + group), data):
        add(group, name)
    if data["preserved_mac_feed"]:
        name = "appcast-arm64.xml"
        paths[name] = (root if flat else Path("feeds")) / name
        return paths
    for arch in feeds.ARCHES:
        group = "macos-" + arch
        base = f"rookieclip-{tag}-{group}"
        for suffix, kind in [(".zip", "portable"), (".dmg", "installer"), (".app.zip", "update")]:
            add(group + "-" + kind, base + suffix, True)
        add(group + "-update", f"appcast-{arch}.xml")
    return paths


def validate(root, data):
    paths = layout(root, data, True)
    require(set(paths.values()) == set(root.iterdir()), "Extra or missing release files")
    for path in paths.values():
        require(path.is_file() and not path.is_symlink() and path.stat().st_size, f"Invalid {path.name}")
        if path.suffix == ".sha256":
            checksum, name = path.read_text(encoding="utf-8-sig").strip().split()
            require(name == path.stem and checksum.lower() == digest(root / name), "Checksum mismatch")
        if path.suffix in (".zip", ".nupkg"):
            with zipfile.ZipFile(path) as archive:
                require(archive.testzip() is None, f"Corrupt {path.name}")
    tag = data["tag"]
    feeds.validate_windows(root, tag)
    old = root / f"{PACKAGE}-{data['previous']}-win-preview-full.nupkg"
    require(digest(old) == data["baseline_sha256"], "Wrong delta baseline")
    with zipfile.ZipFile(root / f"rookieclip-{tag}-windows-x64.zip") as portable, \
            zipfile.ZipFile(root / f"{PACKAGE}-{tag[1:]}-win-preview-full.nupkg") as full:
        metadata = XML.fromstring(full.read(f"{PACKAGE}.nuspec")).find("{*}metadata")
        for field, value in {"id": PACKAGE, "version": tag[1:], "channel": data["channel"],
                             "mainExe": "RookieClip.exe"}.items():
            require(metadata.findtext("{*}" + field) == value, f"Wrong Windows package {field}")
        for exe in ("RookieClip.exe", "rookieclip-daemon.exe"):
            matches = [n for n in full.namelist() if n.endswith("/" + exe)]
            require(len(matches) == 1 and full.read(matches[0]) == portable.read(exe), "Windows binary mismatch")
    if data["preserved_mac_feed"]:
        feed = root / "appcast-arm64.xml"
        require("sha256:" + digest(feed) == data["preserved_mac_feed"], "Mac feed differs from Latest")
        feeds.verify_preserved_feed(root, Path("feeds"), tag)
    for arch in (() if data["preserved_mac_feed"] else feeds.ARCHES):
        build, _ = feeds.validate_mac(root, data["repository"], tag, arch, "-" not in tag)
        require(str(build) == data["build"], "Unexpected Sparkle build")
        old_feed = feeds.parse_feed((Path("feeds") / f"appcast-{arch}.xml").read_bytes())
        require(int(old_feed.findtext(f"{{{feeds.NS}}}version")) < build, "Non-increasing Sparkle build")
        with zipfile.ZipFile(root / f"rookieclip-{tag}-macos-{arch}.app.zip") as app:
            for name in ("RookieClip Launcher", "RookieClip Identity Host", "RookieClip Paste Host"):
                app.getinfo(f"RookieClip.app/Contents/Helpers/{name}.app/Contents/Info.plist")
    return {name: {"sha256": digest(path), "size": path.stat().st_size} for name, path in paths.items()}


def assemble(data):
    ASSETS.mkdir(parents=True)
    for name, path in layout(Path("builds"), data).items():
        shutil.copyfile(path, ASSETS / name)
    record = dict(plan=data, assets=validate(ASSETS, data), run=int(os.environ["GITHUB_RUN_ID"]))
    (ARTIFACT / "manifest.json").write_text(json.dumps(record, indent=2, sort_keys=True))


def verify(data, run_id):
    record = json.loads((ARTIFACT / "manifest.json").read_text())
    require(record["plan"] == data and record["run"] == int(run_id), "Stale or unrelated candidate")
    require(record["assets"] == validate(ASSETS, data), "Artifact changed after validation")
    print(f"Verified {data['tag']} at {data['commit']} from run {run_id}")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        print(f"## {data['tag']} · {len(record['assets'])} verified assets\n"
              f"- Source `{data['source']}`\n- Candidate `{data['commit']}`\n"
              f"- Windows baseline `{data['previous']}`\n- Sparkle `{data['build']}`\n"
              f"- Artifact run [{run_id}](https://github.com/{REPO}/actions/runs/{run_id})", file=summary)
    return record


def publish(data, record):
    require(os.environ["GITHUB_REF"] == "refs/heads/main" and os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch"
            and os.environ.get("PUBLISH") == "true", "Publication not authorized")
    tag, commit = data["tag"], data["commit"]
    preview = "-" in tag
    require(os.getenv("STABLE_VERSION", "") == ("" if preview else tag[1:]), "Release mode changed")
    flags = ["--prerelease"] if preview else ["--prerelease=false"]
    require(api("git/ref/heads/main")["object"]["sha"] == data["source"], "main changed")
    checkout(data["previous"], tag[1:], commit)
    run("git", "push", "--atomic", "origin", f"{commit}:refs/heads/main", f"{commit}:refs/tags/{tag}")
    require(api("git/ref/heads/main")["object"]["sha"] == api(f"git/ref/tags/{tag}")["object"]["sha"]
            == commit, "Published refs disagree")
    run("gh", "release", "create", tag, "--draft", *flags, "--verify-tag", "--latest=false",
        "--target", commit, "--title", f"RookieClip {tag}", "--notes-file", f"docs/releases/{tag}.md")
    run("gh", "release", "upload", tag, *map(str, sorted(ASSETS.iterdir())))
    # A draft does not necessarily resolve through the public /tags route.
    drafts = [r for r in api("releases?per_page=100") if r["tag_name"] == tag]
    require(len(drafts) == 1, "Expected one release draft")
    release = api(f"releases/{drafts[0]['id']}")
    require(release["draft"] and release["prerelease"] == preview and release["target_commitish"] == commit,
            "Draft or SHA mismatch")
    verify_upload(release, record)
    require(api(f"git/ref/tags/{tag}")["object"]["sha"] == commit, "Tag changed during upload")
    run("gh", "release", "edit", tag, "--draft=false", *flags, "--latest=false")
    public = api(f"releases/{release['id']}")
    require(public["tag_name"] == tag and not public["draft"] and public["prerelease"] == preview
            and public["published_at"], "Release was not published as planned")
    verify_upload(public, record)
    print(public["html_url"])


def verify_upload(release, record):
    uploaded = {}
    for asset in release["assets"]:
        require(asset["state"] == "uploaded", "Incomplete upload")
        uploaded[asset["name"]] = dict(sha256=(asset["digest"] or "").removeprefix("sha256:"),
                                       size=asset["size"])
    require(uploaded == record["assets"] and len(uploaded) == len(release["assets"]),
            "Uploaded assets disagree with verified candidate")


def main(action):
    if action == "checkout":
        checkout(os.environ["PREVIOUS"], os.environ["VERSION"], os.environ["CANDIDATE"])
        return
    data = plan()
    if action == "plan":
        print(json.dumps(data, indent=2))
        output(baseline_sha256=data["baseline_sha256"], name=artifact_name(data), commit=data["commit"], tag=data["tag"],
               version=data["tag"][1:], previous=data["previous"], reuse=reuse(data))
        return
    require(artifact_name(data) == os.environ["ARTIFACT_NAME"], "Release inputs changed")
    if action == "assemble":
        assemble(data)
    elif action in ("verify", "publish"):
        record = verify(data, os.environ["BUILD_RUN"])
        if action == "publish":
            publish(data, record)
    else:
        raise ValueError(action)


if __name__ == "__main__":
    main(sys.argv[1])
