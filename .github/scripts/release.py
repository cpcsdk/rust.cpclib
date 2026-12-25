#!/usr/bin/env python3
"""The version of a release, and the text of its page.

    release.py set 0.12.0        writes the version in the workspace and in the VS Code extension
    release.py check [v0.12.0]   fails when they differ, or are not this tag's
    release.py notes v0.12.0     prints the text of the release's page

The tag v0.12.0-rc1 is a release candidate of the version 0.12.0: the files say 0.12.0.
Plain Python 3, no packages. `set` needs cargo.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CARGO = ROOT / "Cargo.toml"
PACKAGES = [ROOT / "cpclib-vscode/package.json", ROOT / "cpclib-vscode/package-lock.json"]
WORKSPACE = re.compile(r'(?ms)^\[workspace\.package\]\nversion = "([^"]+)"')
# the crates of the workspace, as its members depend on them
CRATE = re.compile(r'(?m)^(cpclib[\w-]*) = \{ *version = "([^"]+)", *path = ')


def fail(message):
    sys.exit(f"error: {message}")


def of_tag(tag):
    match = re.fullmatch(r"v(\d+\.\d+\.\d+)(-rc[1-9]\d*)?", tag)
    return match[1] if match else fail(f"{tag}: not a tag of a release (v1.2.3 or v1.2.3-rc4)")


def workspace_version():
    match = WORKSPACE.search(CARGO.read_text(encoding="utf-8"))
    return match[1] if match else fail("Cargo.toml: no version of the workspace")


def section(version):
    """What CHANGELOG.md says of `version`, without its title."""
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    match = re.search(rf"(?ms)^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## |\Z)", text)
    if not match or not match[1].strip():
        fail(f"CHANGELOG.md says nothing of {version}")
    return match[1].strip()


def check(tag):
    version = workspace_version()
    wrong = [
        f"Cargo.toml: {name} {found}, not {version}"
        for name, found in CRATE.findall(CARGO.read_text(encoding="utf-8"))
        if found != version
    ]
    for path in PACKAGES:
        package = json.loads(path.read_text(encoding="utf-8"))
        found = {package["version"], package.get("packages", {}).get("", package)["version"]}
        if found != {version}:
            wrong.append(f"{path.relative_to(ROOT)}: {', '.join(sorted(found))}, not {version}")
    if tag and of_tag(tag) != version:
        wrong.append(f"the tag is {tag}, the version {version}")
    if wrong:
        fail("\n".join(wrong))
    if tag:
        section(version)
    print(version)


def write(version):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        fail(f"{version}: not a version (1.2.3)")
    text = CARGO.read_text(encoding="utf-8")
    text = WORKSPACE.sub(lambda m: m[0].replace(m[1], version), text)
    text = CRATE.sub(lambda m: m[0].replace(f'"{m[2]}"', f'"{version}"'), text)
    CARGO.write_text(text, encoding="utf-8")
    for path in PACKAGES:
        text = path.read_text(encoding="utf-8")
        # the extension's own version comes first: twice in the lockfile
        count = 2 if path.name == "package-lock.json" else 1
        text = re.sub(r'(?m)^( +"version": )"[^"]+"', rf'\g<1>"{version}"', text, count=count)
        path.write_text(text, encoding="utf-8")
    command = ["cargo", "metadata", "--format-version", "1"]
    subprocess.run(command, cwd=ROOT, stdout=subprocess.DEVNULL, check=True)
    check(None)


def notes(tag):
    table = (ROOT / ".github/release.md").read_text(encoding="utf-8")
    lines = [
        line.replace("/releases/download/latest/", f"/releases/download/{tag}/")
        for line in table.splitlines()
        # those of the development builds only
        if not line.startswith(("Built from every change", "`bndbuild`, `bndbuild.exe`"))
    ]
    print("Each archive has all the programs, or the one it is named after.\n")
    print("\n".join(lines).strip())
    print(f"\n## Changes\n\n{section(of_tag(tag))}")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["set", version]:
            write(version)
        case ["check"]:
            check(None)
        case ["check", tag]:
            check(tag)
        case ["notes", tag]:
            notes(tag)
        case _:
            sys.exit(__doc__)
