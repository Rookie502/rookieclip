"""Fast pre-release checks. No network, remote refs or credentials required."""
import os
from pathlib import Path
import unittest
from unittest.mock import patch, call

import prerelease as release


class Tests(unittest.TestCase):
    def test_increment(self):
        for current, previous, expected in [
            ("1.0.0-rc.1", "0.1.0-beta.13", "1.0.0-rc.1"),
            ("2.1.0-beta.9", "2.1.0-beta.9", "2.1.0-beta.10"),
            ("2.1.0-rc.2", "2.1.0-beta.9", "2.1.0-rc.2"),
            ("2.1.0", "2.1.0", "2.1.1-beta.1"),
        ]:
            self.assertEqual(release.next_version(current, previous), expected)
        for current, previous in [("2.1.0", "2.1.0-beta.9"), ("2.0.0", "2.1.0"),
                                  ("2.1.0-beta.9999", "2.1.0-beta.9999")]:
            with self.assertRaises(ValueError):
                release.next_version(current, previous)

    def test_stable_requires_explicit_matching_published_rc(self):
        rc = "1.0.0-rc.2"
        self.assertEqual(release.next_version(rc, rc, "1.0.0"), "1.0.0")
        self.assertEqual(release.next_version(rc, rc), "1.0.0-rc.3")
        for current, previous, target in [
            (rc, "0.1.0-beta.13", "1.0.0"), (rc, rc, "1.0.1"), (rc, rc, "v1.0.0"),
            (rc, rc, "1.0.0-rc.2"), ("1.0.0-beta.1", "1.0.0-beta.1", "1.0.0"),
        ]:
            with self.assertRaises(ValueError):
                release.next_version(current, previous, target)

    def test_windows_patch_requires_next_stable_version(self):
        self.assertEqual(release.next_version("1.0.0", "1.0.0", "1.0.1", True), "1.0.1")
        for target in ("", "1.0.0", "1.0.2", "1.1.0", "1.0.1-rc.1"):
            with self.assertRaises(ValueError):
                release.next_version("1.0.0", "1.0.0", target, True)
        with self.assertRaises(ValueError):
            release.next_version("1.0.0", "1.0.0", "1.0.1")

    def test_reproducible_candidate(self):
        source = release.run("git", "rev-parse", "HEAD")
        current = release.tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
        version = release.next_version(current, current)
        sha = release.candidate(source, version, current)
        self.assertEqual(sha, release.candidate(source, version, current))
        self.assertEqual(release.run("git", "rev-parse", "HEAD"), source)
        self.assertEqual(release.run("git", "rev-parse", sha + "^"), source)
        for name in ("Cargo.toml", "Cargo.lock"):
            self.assertIn(f'version = "{version}"', release.run_git_blob(sha, name))

    def test_baseline(self):
        def entry(version):
            asset = dict(state="uploaded", digest="sha256:" + "a"*64)
            return dict(tag_name="v"+version, published_at="date", prerelease=True, draft=False,
                        assets=[dict(asset, name=release.MANIFEST),
                                dict(asset, name=f"{release.PACKAGE}-{version}-win-preview-full.nupkg")])
        old, new = entry("1.0.0-beta.9"), entry("1.0.0-beta.10")
        self.assertEqual(release.baseline([new, old])[0], "1.0.0-beta.10")
        new["assets"].pop()
        with self.assertRaises(ValueError):
            release.baseline([old, new])

    def test_reuse_requires_same_plan_and_success(self):
        data = dict(source="a"*40, key="key", baseline_sha256="x", profile="release")
        row = dict(head_sha=data["source"], id=17, head_repository=dict(full_name=release.REPO),
                   event="push", head_branch="main", conclusion="success", path=release.WORKFLOW)
        artifact = dict(name=release.artifact_name(data), expired=False)
        def api(endpoint):
            return {"artifacts": [artifact]} if "artifacts" in endpoint else {"workflow_runs": [row]}
        with patch.object(release, "api", api):
            self.assertEqual(release.reuse(data), 17)
            for field in data:
                self.assertFalse(release.reuse({**data, field: "changed"}))
            artifact["expired"] = True
            self.assertFalse(release.reuse(data))
            artifact["expired"] = False
            row["event"] = "pull_request"
            self.assertFalse(release.reuse(data))
            row["event"], row["conclusion"] = "push", "failure"
            self.assertFalse(release.reuse(data))

    def test_simulated_promotion_never_publishes_a_bad_draft(self):
        for preview in (True, False):
            with self.subTest(preview=preview):
                self.simulate_promotion(preview)

    def simulate_promotion(self, preview):
        data = dict(tag="v1.2.3-beta.7" if preview else "v1.2.3",
                    previous="1.2.3-beta.6" if preview else "1.2.3-rc.1", source="a"*40, commit="b"*40)
        record = dict(assets={"asset": dict(sha256="a"*64, size=123)})
        for changed in (None, "digest", "tag", "draft", "source", "mode"):
            asset = dict(name="asset", size=123, state="uploaded", digest="sha256:"+"a"*64)
            draft = dict(tag_name=data["tag"], id=1, draft=True, prerelease=preview != (changed == "mode"),
                         target_commitish=data["commit"], assets=[asset])
            if changed == "digest":
                asset["digest"] = "sha256:"+"0"*64
            if changed == "draft":
                draft["target_commitish"] = data["source"]
            def ref(sha):
                return {"object": {"sha": sha}}

            head = ref(data["source"])
            commit = ref(data["commit"])
            wrong = ref("0"*40)
            responses = [
                wrong if changed == "source" else head, commit, commit, [draft], draft,
                wrong if changed == "tag" else commit,
                dict(draft, draft=False, published_at="now", html_url="mock://verified"),
            ]
            with patch.dict(os.environ, GITHUB_REF="refs/heads/main", GITHUB_EVENT_NAME="workflow_dispatch",
                            PUBLISH="true", STABLE_VERSION="" if preview else "1.2.3"), \
                    patch.object(release, "api", side_effect=responses), \
                    patch.object(release, "checkout"), patch.object(release, "run") as command, \
                    patch.object(release, "ASSETS") as assets:
                assets.iterdir.return_value = [Path("asset")]
                if changed:
                    with self.assertRaises(ValueError):
                        release.publish(data, record)
                else:
                    release.publish(data, record)
                publish = call("gh", "release", "edit", data["tag"], "--draft=false",
                               "--prerelease" if preview else "--prerelease=false", "--latest=false")
                self.assertEqual(publish in command.call_args_list, changed is None)

    def test_publication_requires_explicit_main_dispatch(self):
        for ref, event, flag in [("refs/heads/main", "push", "true"),
                                 ("refs/heads/main", "workflow_dispatch", "false"),
                                 ("refs/heads/topic", "workflow_dispatch", "true")]:
            with patch.dict(os.environ, GITHUB_REF=ref, GITHUB_EVENT_NAME=event, PUBLISH=flag):
                with self.assertRaises(ValueError):
                    release.publish({}, {})


if __name__ == "__main__":
    unittest.main()
