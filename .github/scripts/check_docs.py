"""Check documentation paths in the Git index and files in the Pages build."""

from html import unescape
from html.parser import HTMLParser
from pathlib import Path
import posixpath
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit

tracked = set(subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0")) - {""}
site = Path(sys.argv[1])
built = {p.relative_to(site).as_posix() for p in site.rglob("*") if p.is_file()}
errors = []


def check(source, link, files):
    url = urlsplit(link)
    if url.scheme or url.netloc:
        if not link.startswith("https://github.com/gyf2026/MemoBaton/blob/main/"):
            return
        target = unquote(url.path.split("/blob/main/", 1)[1])
        files = tracked
    elif url.path:
        target = posixpath.normpath(posixpath.join(posixpath.dirname(source), unquote(url.path)))
    else:
        return
    if target != "." and target not in files and not any(f.startswith(target + "/") for f in files):
        errors.append(f"{source} -> {link}")


class Links(HTMLParser):
    def __init__(self, source, files):
        super().__init__()
        self.source = source
        self.files = files
        self.ids = set()
        self.fragments = set()

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key == "id":
                self.ids.add(value)
            if key in ("src", "href", "poster") and value:
                check(self.source, value, self.files)
                if value.startswith("#"):
                    self.fragments.add(value[1:])


for name in sorted(tracked):
    if name.endswith(".md"):
        body = re.sub(r"^```.*?^```", "", Path(name).read_text(encoding="utf-8"), flags=re.S | re.M)
        for link in re.findall(r"\]\(([^\s)]+)", body):
            check(name, link, tracked)
        Links(name, tracked).feed(body)
    if name.endswith(".html") and name.startswith("website/"):
        Links(name, tracked).feed(Path(name).read_text(encoding="utf-8"))

page = Links("index.html", built)
page.feed((site / "index.html").read_text(encoding="utf-8"))
errors.extend(f"Missing site anchor #{anchor}" for anchor in page.fragments - page.ids)
# Prevent the marketing pages from silently falling back to the other language.
for suffix, readme in [("", "README.md"), (".zh-CN", "README.zh-CN.md")]:
    body = Path(readme).read_text(encoding="utf-8")
    for stem, ext in [("banner", "svg"), ("demo/desktop", "png"), ("demo/mobile", "png"), ("demo/handoff", "gif")]:
        media = f"assets/{stem}{suffix}.{ext}"
        if "docs/" + media not in body:
            errors.append(f"{readme} should include {media}")
        if stem != "banner" and media not in built:
            errors.append(f"Missing site media {media}")

# Keep the commands users paste identical across languages and the built site.
homepage = unescape((site / "index.html").read_text(encoding="utf-8"))
for script in ("install-macos.sh", "install-windows.ps1"):
    url = "https://github.com/gyf2026/MemoBaton/releases/latest/download/" + script
    commands = [line for line in Path("README.md").read_text(encoding="utf-8").splitlines() if url in line]
    if len(commands) != 1 or f"<code>{commands[0]}</code>" not in homepage:
        errors.append(f"Missing or inconsistent one-line installer for {script}")
        continue
    for guide in ("README.zh-CN.md", "docs/GETTING_STARTED.md", "docs/GETTING_STARTED.zh-CN.md"):
        if commands[0] not in Path(guide).read_text(encoding="utf-8").splitlines():
            errors.append(f"{guide} should include the same command for {script}")

if errors:
    raise SystemExit("\n".join(errors))
print(f"Checked repository documentation and {len(built)} static site files")
