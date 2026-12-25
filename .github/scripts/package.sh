#!/usr/bin/env bash
# The files of the "latest" release for one system: package.sh <system> <programs' folder> <suffix>
#   release/cpclib-<system>.tar.gz (.zip for Windows): every program
#   release/bndbuild<suffix>, release/cpclib-lsp<suffix>: alone, for what downloads them
#   (bemu, `bndbuild --update self`)
set -euo pipefail

system=$1
programs=$2
suffix=$3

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

cp README.md "$folder"
case "$system" in
    windows-*) 7z a -bd "release/$folder.zip" "$folder" ;;
    *) tar -czf "release/$folder.tar.gz" "$folder" ;;
esac
for program in bndbuild cpclib-lsp; do
    cp "$folder/$program$exe" "release/$program$suffix"
done
ls -l "$folder" release
