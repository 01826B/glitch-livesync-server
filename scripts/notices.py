import collections
import os
import pathlib
import re
import subprocess
import sys
import tomllib

NOTICE = re.compile(r"(?i)(un)?licen[sc]e|copying|copyright|notice")
COMMON = pathlib.Path("/usr/share/common-licenses")

registry = pathlib.Path(os.environ.get("CARGO_HOME", pathlib.Path.home() / ".cargo")) / "registry/src"
tree = subprocess.check_output(
    ["cargo", "tree", "--locked", "-e", "normal,no-proc-macro", "--prefix", "none", "-f", "{p}"], text=True
)
root, *packages = dict.fromkeys(line.removesuffix(" (*)") for line in tree.splitlines())
texts = collections.defaultdict(list)
print("Third-party components in /mangayomi-livesync\n")
print("Rust standard library: see rust-standard-library.html")
print("Web pages: see web.md")
print("Debian packages: see /usr/share/doc/*/copyright, sources at https://snapshot.debian.org/\n")
for package in sorted(packages):
    name, version = package.split()[:2]
    version = version.removeprefix("v")
    source = next(registry.glob(f"*/{name}-{version}"), None)
    if not source:
        sys.exit(f"{package}: source not found")
    about = tomllib.loads((source / "Cargo.toml").read_text())["package"]
    license = about.get("license") or "see text"
    print(f"{name} {version}\n  License: {license}")
    print(f"  Source: https://static.crates.io/crates/{name}/{name}-{version}.crate")
    files = sorted(f for f in source.rglob("*") if f.is_file() and NOTICE.match(f.name) and f.suffix != ".rs")
    if not files:
        common = next((c for c in ("MPL-2.0", "Apache-2.0") if c in license), None)
        if not common:
            sys.exit(f"{package}: license text not found")
        files = [COMMON / common]
        authors = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in about.get("authors", []))
        print(f"  Copyright: {authors or 'the ' + name + ' authors'}")
    for file in files:
        texts[file.read_text(errors="replace").strip()].append(f"{name} {version}: {file.name}")
for text, users in texts.items():
    print("\n" + "=" * 80 + "\n" + "\n".join(users) + "\n" + "-" * 80 + "\n" + text)
