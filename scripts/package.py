"""Package a native Linux build with a repeatable archive and a checksum."""
import gzip
import hashlib
from pathlib import Path
import subprocess
import sys
import tarfile


def package(binary, host):
    if not sys.platform.startswith("linux") or not host:
        raise SystemExit("Package on the target Linux host")
    if str(Path.home()).encode() + b"/" in binary.read_bytes():
        raise SystemExit("Local home directory present in the executable")
    version = subprocess.check_output([binary.resolve(), "--version"], text=True).split()[1]
    name = f"kinetty-{version}-{host}"
    dest = binary.parent.parent / "dist"
    dest.mkdir(exist_ok=True)
    archive = dest / f"{name}.tar.gz"
    files = [
        (binary, "bin/kinetty"),
        *[(Path(p), p) for p in (
            "LICENSE", "README.md", "CONVENTIONS.md", "ARCHITECTURE.md", "docs/manual.md", "docs/images/demo.webp",
            "docs/images/dialogue.webp", "src/session.rs", "examples/review.py",
            "examples/demo.sh", "completions/kinetty.bash", "completions/_kinetty", "completions/kinetty.fish",
        )],
    ]
    with archive.open("wb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as stream:
        with tarfile.open(fileobj=stream, mode="w|") as tar:
            for source, path in files:
                info = tarfile.TarInfo(f"{name}/{path}")
                info.mode = 0o755 if source == binary else 0o644
                info.size = source.stat().st_size
                with source.open("rb") as data:
                    tar.addfile(info, data)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    archive.with_suffix(".gz.sha256").write_text(f"{digest}  {archive.name}\n")
    print(archive)


if __name__ == "__main__":
    package(Path(sys.argv[1]), sys.argv[2])
