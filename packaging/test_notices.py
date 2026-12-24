"""Tests for notices.py. Run: python3 -I packaging/test_notices.py"""
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import notices


def tree(root, files):
    for name, text in files.items():
        p = root / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
    return root


class Notices(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.t = pathlib.Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)

    def crate(self, name, files, licence="MIT"):
        return {"name": name, "version": "1.0", "license": licence, "authors": ["A. Author"], "dir": tree(self.t / name, files)}

    def test_licence_texts_are_copied_once_and_name_their_crates(self):
        out = notices.crate_section([
            self.crate("one", {"LICENSE-MIT": "MIT TEXT", "src/lib.rs": "code"}),
            self.crate("two", {"LICENSE": "MIT TEXT", "vendor/cpp/COPYING": "VENDORED TEXT"}),
        ])
        self.assertEqual(out.count("MIT TEXT"), 1)
        self.assertIn("VENDORED TEXT", out)
        self.assertNotIn("code\n", out)
        self.assertIn("one 1.0, two 1.0", out)
        self.assertIn("https://crates.io/crates/one/1.0", out)

    def test_a_crate_without_a_licence_file_is_listed_with_its_authors(self):
        out = notices.crate_section([self.crate("bare", {"src/lib.rs": ""}, "Apache-2.0")])
        self.assertIn("no licence file", out)
        self.assertIn("bare 1.0 (Apache-2.0), A. Author", out)

    def test_slint_is_left_out_of_recorder_gpui_only(self):
        crates = [self.crate("slint", {}), self.crate("i-slint-core", {}), self.crate("serde", {})]
        self.assertEqual([c["name"] for c in notices.linked(crates, "recorder-gpui")], ["serde"])
        self.assertEqual(len(notices.linked(crates, "recorder-rs")), 3)

    def test_ffmpeg_section_has_the_archive_licence_and_where_the_source_is(self):
        d = tree(self.t / "ffmpeg-n9.1-55-g7b14643730-linux64-gpl-9.1", {"LICENSE.txt": "GNU GENERAL PUBLIC LICENSE v3 TEXT"})
        out = notices.ffmpeg_section(d, "https://example.org/src")
        self.assertIn("GNU GENERAL PUBLIC LICENSE v3 TEXT", out)
        self.assertIn("https://example.org/src", out)
        self.assertIn("github.com/FFmpeg/FFmpeg/commit/7b14643730", out)
        self.assertNotIn("Do not give", out)

    def test_without_a_source_address_the_file_says_not_to_distribute(self):
        d = tree(self.t / "ffmpeg-9.1-full_build-shared", {"LICENSE": "GNU GENERAL PUBLIC LICENSE", "README.txt": "Source Code: https://github.com/FFmpeg/FFmpeg/commit/74e4393595\nlibx264 1"})
        out = notices.ffmpeg_section(d, "none")
        self.assertIn("Do not give this program to anyone", out)
        self.assertIn("libx264 1", out)

    def test_own_licences_and_the_default_source_address(self):
        out = notices.own_section()
        self.assertIn("PolyForm Strict License 1.0.0", out)
        self.assertIn("Lucide", out)
        self.assertRegex(notices.default_source_url(), r"^https://github\.com/bangmaple/recorder-rs/releases/tag/v\d")

    def test_the_phone_page_licences_come_with_the_remote_feature_only(self):
        self.assertEqual(notices.web_section("gpui-ui,mcp"), "")
        out = notices.web_section("gpui-ui,remote")
        for name in ("## react-dom ", "## sonner ", "## tailwindcss "):
            self.assertIn(name, out)

    def test_only_the_builds_with_hosted_source_get_the_default_address(self):
        self.assertEqual(notices.source_for(self.t / notices.SOURCED[0], None), notices.default_source_url())
        self.assertEqual(notices.source_for(self.t / "ffmpeg-9.1-full_build-shared", None), "none")
        self.assertEqual(notices.source_for(self.t / "x", "https://example.org/src"), "https://example.org/src")

    def test_a_folder_without_the_gpl_text_stops_the_build(self):
        with self.assertRaises(SystemExit):
            notices.ffmpeg_section(tree(self.t / "x", {"README.txt": "hi"}), "none")


if __name__ == "__main__":
    unittest.main()
