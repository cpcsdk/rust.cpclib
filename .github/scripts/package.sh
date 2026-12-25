#!/usr/bin/env bash
# The files of the "latest" release for one system: package.sh <system> <programs' folder>
#   release/cpclib-<system>.tar.gz (.zip for Windows): every program, in a folder
#   release/bndbuild-<system>.tar.gz, release/cpclib-lsp-<system>.tar.gz (.zip): the program,
#   for who wants only it and what downloads it (bemu, `bndbuild --update self`)
#   release/bndbuild, release/cpclib-lsp (.exe), for Linux and Windows on x86_64 only: what the
#   programs before these archives download. To remove once nobody has them.
set -euo pipefail

system=$1
programs=$2

folder="cpclib-$system"
rm -rf release "$folder"
mkdir -p release "$folder"
case "$system" in
    windows-*) exe=.exe; find "$programs" -maxdepth 1 -type f -name '*.exe' -exec cp {} "$folder" \; ;;
    *) exe=; find "$programs" -maxdepth 1 -type f -perm -u+x ! -name '*.*' -exec cp {} "$folder" \; ;;
esac

# built on this machine: they start on it
"$folder/bndbuild$exe" --version
"$folder/cpclib-lsp$exe" --version
"$folder/basm$exe" --version

release=$PWD/release
# <name of the archive> <folder> <what goes in it, from there>
archive() {
    (
        cd "$2"
        case "$system" in
            windows-*) 7z a -bd "$release/$1-$system.zip" "$3" ;;
            *) tar -czf "$release/$1-$system.tar.gz" "$3" ;;
        esac
    )
}

cp README.md "$folder"
archive cpclib . "$folder"
for program in bndbuild cpclib-lsp; do
    archive "$program" "$folder" "$program$exe"
    case "$system" in
        linux-x86_64 | windows-x86_64) cp "$folder/$program$exe" release ;;
    esac
done
ls -l "$folder" release
