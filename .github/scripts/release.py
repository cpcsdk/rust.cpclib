#!/usr/bin/env python3
"""The version of a release, and the text of its page.

    release.py set 0.12.0        writes the version in the workspace and in the VS Code extension
    release.py check [v0.12.0]   fails when they differ, or are not this tag's
    release.py notes v0.12.0     prints the text of the release's page
    release.py crates            lists the crates of crates.io, in the order to publish them
    release.py compile           compiles from its package each of those that are not there yet
    release.py publish           compiles them, asks, and publishes them on crates.io
    release.py upload            publishes them without compiling nor asking: for the Release
                                 workflow, which has compiled them and was given an approval

`publish` cannot be undone: a version of a crates.io crate is there for good. It can be stopped
and started again: it goes on with what is missing. It wants the commit of the tag, and `cargo login` or CARGO_REGISTRY_TOKEN.
crates.io takes one new crate every ten minutes after the first five: when it says to wait, the
script waits.

The tag v0.12.0-rc1 is a release candidate of the version 0.12.0: the files say 0.12.0.
Plain Python 3, no packages. `set`, `crates` and `publish` need cargo.
"""

import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from graphlib import TopologicalSorter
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


def crates():
    """The crates to publish, each after those it depends on."""
    command = ["cargo", "metadata", "--format-version", "1", "--no-deps"]
    result = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True)
    packages = {package["name"]: package for package in json.loads(result.stdout)["packages"]}
    # cargo's `publish = false` is an empty list of registries
    public = {name for name, package in packages.items() if package["publish"] != []}
    wrong, graph = [], {}
    for name in sorted(public):
        # the development dependencies too: cargo looks for them on crates.io
        needs = {d["name"] for d in packages[name]["dependencies"] if d["name"] in packages and d["name"] != name}
        wrong += [f"{name} needs {need}, which is not published" for need in sorted(needs - public)]
        wrong += [f"{name} has no {key}" for key in ("description", "license") if not packages[name][key]]
        graph[name] = sorted(needs & public)
    if wrong:
        fail("\n".join(wrong))
    return list(TopologicalSorter(graph).static_order())


def published(name):
    """The versions of `name` on crates.io, the oldest first."""
    folder = f"{len(name)}" if len(name) < 3 else f"3/{name[0]}" if len(name) == 3 else f"{name[:2]}/{name[2:4]}"
    try:
        with urllib.request.urlopen(f"https://index.crates.io/{folder}/{name}", timeout=30) as reply:
            return [json.loads(line)["vers"] for line in reply.read().decode().splitlines() if line]
    except urllib.error.HTTPError as error:
        if error.code in (404, 410, 451):
            return []
        raise


def missing(version):
    """The crates whose `version` is not on crates.io, in the order to publish them."""
    todo = []
    for name in crates():
        versions = published(name)
        state = "published" if version in versions else f"to publish ({versions[-1] if versions else 'new'})"
        print(f"{name:28} {state}")
        if version not in versions:
            todo.append(name)
    print(f"{len(todo)} to publish as {version}")
    return todo


def seconds_to_wait(output):
    """How long crates.io says to wait, when it refused because of its limits; else nothing."""
    if "429" not in output:
        return None
    match = re.search(r"try again after (\w{3}, \d{2} \w{3} \d{4} \d{2}:\d{2}:\d{2} GMT)", output)
    if not match:
        return 600
    return max(0, (parsedate_to_datetime(match[1]) - datetime.now(timezone.utc)).total_seconds()) + 5


def to_publish():
    """The version of the release this commit is, and its crates that are not on crates.io."""
    check(None)
    version = workspace_version()
    todo = missing(version)
    git = ["git", "status", "--porcelain"]
    changes = subprocess.run(git, cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True).stdout.rstrip()
    if changes:
        fail(f"there are changes that are not committed (commit, stash or ignore them):\n{changes}")
    tags = subprocess.run(["git", "tag", "--points-at", "HEAD"], cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True)
    if f"v{version}" not in tags.stdout.split():
        fail(f"this commit is not the release's: git checkout v{version}")
    return version, todo


def compile_packages(todo):
    if not todo:
        return
    print("Compiling each crate from its package...", flush=True)
    packages = [argument for name in todo for argument in ("--package", name)]
    subprocess.run(["cargo", "publish", "--dry-run", *packages], cwd=ROOT, check=True)


def publish():
    version, todo = to_publish()
    if not todo:
        return
    compile_packages(todo)
    if input(f"Publish {len(todo)} crates as {version}, for good? Type the version: ").strip() != version:
        fail("nothing was published")
    upload(todo)


def upload(todo):
    for done, name in enumerate(todo, 1):
        print(f"[{done}/{len(todo)}] {name}", flush=True)
        # compiled before; cargo waits until the crate can be used by the next ones
        command = ["cargo", "publish", "--no-verify", "--package", name]
        while True:
            result = subprocess.run(command, cwd=ROOT, stderr=subprocess.PIPE, text=True)
            sys.stderr.write(result.stderr)
            if result.returncode == 0:
                break
            wait = seconds_to_wait(result.stderr)
            if wait is None:
                fail(f"{name} was not published: start again once it is solved, the rest goes on from it")
            print(f"crates.io says to wait: {wait / 60:.0f} minutes", flush=True)
            time.sleep(wait)


if __name__ == "__main__":
    # no `match`: the python3 of macOS is 3.9
    command, arguments = (sys.argv[1], sys.argv[2:]) if len(sys.argv) > 1 else (None, [])
    if command == "set" and len(arguments) == 1:
        write(arguments[0])
    elif command == "check" and len(arguments) <= 1:
        check(arguments[0] if arguments else None)
    elif command == "notes" and len(arguments) == 1:
        notes(arguments[0])
    elif command == "crates" and not arguments:
        missing(workspace_version())
    elif command == "compile" and not arguments:
        compile_packages(missing(workspace_version()))
    elif command == "upload" and not arguments:
        upload(to_publish()[1])
    elif command == "publish" and not arguments:
        publish()
    else:
        sys.exit(__doc__)
