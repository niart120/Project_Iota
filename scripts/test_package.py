import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from package import write_package


class PackageTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.out = self.root / "candidate.zip"
        self.exe = self.root / "iota.exe"
        self.docs = {
            "docs/settings.md",
            "docs/client.md",
            "docs/input.md",
            "docs/media.md",
            "docs/windows.md",
            "docs/openapi.json",
            "docs/mcp-tools.json",
        }
        (self.root / "docs").mkdir()
        for name in self.docs | {
            "iota.exe",
            "LICENSE",
            "README.md",
            "README.dist.md",
            "iota.example.toml",
            "docs/acceptance-plan.md",
            "docs/measurements.json",
        }:
            (self.root / name).write_bytes(name.encode())
        dep = self.root / "serialport"
        dep.mkdir()
        self.package = {
            "name": "serialport",
            "version": "4.99.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "license": "MPL-2.0",
            "manifest_path": str(dep / "Cargo.toml"),
        }
        (self.root / "Cargo.lock").write_text(
            '[[package]]\nname = "serialport"\nversion = "4.99.0"\n'
            f'source = "{self.package["source"]}"\nchecksum = "{"ab" * 32}"\n'
        )
        (dep / "LICENSE").write_bytes(b"license body\r\n")
        (dep / "NOTICE").write_bytes(b"author notice\n")

    def build(self):
        write_package(self.root, self.exe, [self.package], self.out)

    def test_only_distribution_files_and_versioned_source_link(self):
        self.build()
        with ZipFile(self.out) as z:
            self.assertCountEqual(
                z.namelist(),
                self.docs
                | {
                    "iota.exe",
                    "LICENSE",
                    "README.md",
                    "iota.example.toml",
                    "third-party/THIRD-PARTY.txt",
                },
            )
            self.assertEqual(z.read("README.md"), b"README.dist.md")
            self.assertEqual(z.read("LICENSE"), (self.root / "LICENSE").read_bytes())
            notices = z.read("third-party/THIRD-PARTY.txt")
            for value in [
                b"license body\r\n",
                b"author notice\n",
                b"https://crates.io/api/v1/crates/serialport/4.99.0/download",
                b"ab" * 32,
            ]:
                self.assertIn(value, notices)

    def test_invalid_package_preserves_previous_zip(self):
        self.out.write_bytes(b"previous")
        expected = set(self.root.iterdir())
        for name, replacement in [
            ("README.dist.md", None),
            ("docs/media.md", None),
            ("serialport/LICENSE", None),
            ("LICENSE", None),
            ("LICENSE", b"  \n"),
            ("iota.exe", b"MZ!" + str(Path.home() / ".rustup").encode()),
            ("iota.exe", b"MZ!" + str(self.root / "iota.pdb").encode("utf-16-le")),
        ]:
            with self.subTest(name=name, missing=replacement is None):
                path = self.root / name
                saved = path.read_bytes()
                if replacement is None:
                    path.unlink()
                else:
                    path.write_bytes(replacement)
                with self.assertRaises((FileNotFoundError, ValueError)):
                    self.build()
                self.assertEqual(self.out.read_bytes(), b"previous")
                path.write_bytes(saved)
                self.assertEqual(set(self.root.iterdir()), expected)

    def test_no_link_for_unverified_source(self):
        self.package["version"] = "5.0.0"
        with self.assertRaises(ValueError):
            self.build()
        self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
