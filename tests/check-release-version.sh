#!/bin/sh
# Verify a staged native CLI identifies as the exact release tag version.
set -eu

tag=${1:?usage: check-release-version.sh TAG BINARY}
binary=${2:?usage: check-release-version.sh TAG BINARY}

if ! printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$'; then
    printf 'invalid release tag: %s\n' "$tag" >&2
    exit 1
fi

expected=${tag#v}
if ! output=$("$binary" --version); then
    printf 'could not read built CLI version from %s\n' "$binary" >&2
    exit 1
fi
# Git Bash can retain a native Windows program's CR before command substitution.
output=$(printf '%s' "$output" | tr -d '\r')
if [ "$output" != "freeze-thaw $expected" ]; then
    printf 'release tag %s does not match built CLI version %s\n' "$tag" "$output" >&2
    exit 1
fi
