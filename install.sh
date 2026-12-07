#!/bin/sh
set -eu

tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' 0 1 2 15

fetch_and_run() {
    url=$1
    name=$2
    file="$tmpdir/$name"
    curl --proto '=https' --tlsv1.2 -fLsS -o "$file" "$url"
    sh "$file"
}

fetch_and_run \
  https://github.com/audsiui/pish/releases/latest/download/pish-installer.sh \
  pish-installer.sh
fetch_and_run \
  https://github.com/audsiui/aic/releases/latest/download/aic-installer.sh \
  aic-installer.sh

printf '\n安装完成。请新开终端，然后运行 pish setup。\n'
