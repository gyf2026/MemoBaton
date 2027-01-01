"""Check local path leakage in the Android bridge and packaged app."""

from pathlib import Path
import re
import sys
import zipfile


def check(path: Path) -> None:
    aar = path.suffix == ".aar"
    lib = ("jni/" if aar else "lib/") + "arm64-v8a/"
    files = [lib + "libgojni.so"]
    if not aar:
        files += [lib + "libmemobaton_rust_server.so", "assets/web/index.html",
                  "assets/mobile/index.html", "assets/THIRD_PARTY.txt"]
    with zipfile.ZipFile(path) as package:
        for name in files:
            data = package.read(name)
            if not data:
                raise SystemExit(f"{path.name}: empty {name}")
            if name.endswith(".so") and re.search(rb"/(?:Users|home)/|[a-zA-Z]:[\\/]Users[\\/]", data):
                raise SystemExit(f"{path.name}: user directory found in {name}")
        if b"-trimpath=true" not in package.read(files[0]):
            raise SystemExit(f"{path.name}: expected Go -trimpath")
    print(f"{path.name}: package checks passed")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit("usage: check_package.py FILE.aar [FILE.apk ...]")
    for arg in sys.argv[1:]:
        check(Path(arg))
