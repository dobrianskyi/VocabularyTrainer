#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
root=$(pwd)
build="$root/target/arch-package"
mkdir -p "$build" "$root/dist"
archive=vocabulary-trainer.tar.gz
tar -czf "$build/$archive" --transform='s,^,vocabulary-trainer/,' \
    Cargo.toml Cargo.lock build.rs scripts/build-dictionary-db.py src assets packaging/arch/io.github.dobrianskyi.VocabularyTrainer.desktop
cd "$build"
sum=$(sha256sum "$archive")
sed "s/'SKIP'/'${sum%% *}'/" "$root/packaging/arch/PKGBUILD" > PKGBUILD
export CARGO_TARGET_DIR="$root/target" PKGDEST="$root/dist"
makepkg --force
