"""Windows x64 配布候補を作る。リポジトリ直下で Python 3.12 以上を使用。"""

import hashlib
import json
import os
import subprocess
import tempfile
import tomllib
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

TARGET = "x86_64-pc-windows-msvc"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
FILES = (
    "LICENSE",
    "iota.example.toml",
    "docs/settings.md",
    "docs/client.md",
    "docs/input.md",
    "docs/media.md",
    "docs/windows.md",
    "docs/openapi.json",
    "docs/mcp-tools.json",
)


def build_paths(root):
    paths = {Path.home(): "/home", root: "/iota"}
    for key, replacement in [("CARGO_HOME", "/cargo"), ("RUSTUP_HOME", "/rustup")]:
        if os.environ.get(key):
            paths[Path(os.environ[key]).resolve()] = replacement
    return paths


def check_executable(data, root):
    # リンカーなどが埋め込むパスは rustc の置換対象外。ZIP 内の実データも調べる。
    data = data.lower()
    for path in build_paths(root):
        for name in (str(path), path.as_posix()):
            if any(name.encode(enc).lower() in data for enc in ("utf-8", "utf-16-le")):
                raise ValueError("iota.exe にビルド環境のパスが残っています")


def third_party(root, packages):
    with (root / "Cargo.lock").open("rb") as f:
        checksums = {
            (p["name"], p["version"]): p["checksum"]
            for p in tomllib.load(f)["package"]
            if p.get("source") == CRATES_IO
        }

    sections = []
    for p in packages:
        if not p["source"] and Path(p["manifest_path"]).parent == root:
            continue
        name, version = p["name"], p["version"]
        checksum = checksums.get((name, version))
        if p["source"] != CRATES_IO or not checksum or not p["license"]:
            raise ValueError(f"配布元とライセンスを確認してください: {name} {version}")
        header = (
            f"===== {name} {version} ({p['license']}) =====\n"
            f"https://crates.io/crates/{name}/{version}"
        )
        if "MPL-2.0" in p["license"]:
            header += (
                f"\nUnmodified source code (MPL-2.0): "
                f"https://crates.io/api/v1/crates/{name}/{version}/download"
                f"\nSHA-256: {checksum}"
            )
        sections.append(header.encode())

        folder = Path(p["manifest_path"]).parent
        files = sorted(
            f
            for f in folder.iterdir()
            if f.name.lower().startswith(("license", "notice", "copyright", "copying"))
        )
        if not any(f.name.lower().startswith(("license", "copying")) for f in files):
            raise ValueError(f"ライセンス本文がありません: {name} {version}")
        for file in files:
            body = file.read_bytes()
            if not body.strip():
                raise ValueError(f"空の表示ファイルです: {file}")
            sections.append(f"--- {file.name} ---\n".encode() + body)
    return b"\n\n".join(sections) + b"\n"


def write_package(root, exe, packages, out):
    notices = third_party(root, packages)
    out.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as directory:
        tmp = Path(directory) / out.name
        with ZipFile(tmp, "w", compression=ZIP_DEFLATED) as z:
            z.write(exe, "iota.exe")
            z.write(root / "README.dist.md", "README.md")
            for name in FILES:
                z.write(root / name, name)
            # 同じ入力から再梱包したとき、生成時刻だけで ZIP のハッシュが変わるのを防ぐ。
            info = ZipInfo(
                "third-party/THIRD-PARTY.txt", z.getinfo("iota.exe").date_time
            )
            z.writestr(info, notices, compress_type=ZIP_DEFLATED)
        with ZipFile(tmp) as z:
            if not z.read("LICENSE").strip():
                raise ValueError("IOTA の LICENSE が空です")
            check_executable(z.read("iota.exe"), root)
        tmp.replace(out)


def main():
    root = Path.cwd()
    # target.rustflags に追記して .cargo/config.toml の静的 CRT 設定を維持する。
    flags = [f"--remap-path-prefix={p}={to}" for p, to in build_paths(root).items()]
    config = f"target.{TARGET}.rustflags=" + json.dumps(flags, ensure_ascii=False)
    # 環境変数があると Cargo は target.rustflags 全体を無視する。
    env = os.environ.copy()
    env.pop("RUSTFLAGS", None)
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    subprocess.run(
        [
            "cargo", "build", "--release", "--locked",
            "--target", TARGET, "--config", config,
        ],
        env=env,
        check=True,
    )
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--filter-platform",
                TARGET,
            ]
        )
    )
    exe = Path(metadata["target_directory"]) / TARGET / "release/iota.exe"
    root_id = metadata["resolve"]["root"]
    package = next(p for p in metadata["packages"] if p["id"] == root_id)
    out = Path(f"dist/iota-v{package['version']}-windows-x64.zip")
    write_package(root, exe, metadata["packages"], out)
    for path in (exe, out):
        with path.open("rb") as f:
            print(f"{path}  SHA-256 {hashlib.file_digest(f, 'sha256').hexdigest()}")


if __name__ == "__main__":
    main()
