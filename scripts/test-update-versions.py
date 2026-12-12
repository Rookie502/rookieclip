"""Regression checks for moving installed preview builds onto the stable feed."""

import importlib.util
from pathlib import Path
import tempfile
import unittest
import xml.etree.ElementTree as XML

spec = importlib.util.spec_from_file_location("mac_release", Path(__file__).with_name("package-macos-release.py"))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class UpdateVersions(unittest.TestCase):
    def test_build_numbers_increase_across_release_boundaries(self):
        sequence = [
            "0.1.0-beta.9", "0.1.0-beta.10", "0.1.0-beta.11", "0.1.0-beta.9999",
            "0.1.0-rc.1", "0.1.0", "0.1.1-alpha.1", "0.1.1", "0.2.0-beta.1", "0.2.0", "1.0.0",
        ]
        builds = [11] + [int(release.sparkle_version(version)) for version in sequence]
        self.assertEqual(builds, sorted(set(builds)))
        for invalid in ("0.1.0-beta.10000", "0.1", "0.1.0-beta.01", "v0.1.0"):
            with self.assertRaises(ValueError):
                release.sparkle_version(invalid)

    def test_stable_channel_and_manifest_match_the_desktop(self):
        repository = "Rookie502/rookieclip"
        for architecture in ("arm64", "x86_64"):
            name = f"appcast-{architecture}.xml"
            self.assertEqual(release.feed_url(repository, architecture, "0.1.0-beta.11"),
                             f"https://raw.githubusercontent.com/{repository}/macos-preview/{name}")
            self.assertEqual(release.feed_url(repository, architecture, "0.1.0"),
                             f"https://github.com/{repository}/releases/latest/download/{name}")
            with tempfile.TemporaryDirectory() as directory:
                feed = Path(directory) / name
                bundle = feed.with_name(f"rookieclip-v0.1.0-macos-{architecture}.app.zip")
                bundle.write_bytes(b"test")
                build = release.sparkle_version("0.1.0")
                release.appcast(feed, repository, "0.1.0", build, bundle, "test-signature")
                item = XML.parse(feed).find("channel/item")
                self.assertEqual(item.findtext(f"{{{release.NS}}}version"), build)
                self.assertEqual(item.findtext(f"{{{release.NS}}}shortVersionString"), "0.1.0")
                self.assertEqual(item.find("enclosure").get("url"),
                                 f"https://github.com/{repository}/releases/download/v0.1.0/{bundle.name}")


if __name__ == "__main__":
    unittest.main()
