#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --locked
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
base="$data/VocabularyTrainer"
install -Dm755 target/debug/vocabulary-trainer "$base/bin/vocabulary-trainer"
mkdir -p "$base/resources" "$data/applications"
install -m644 assets/translate.cjs "$base/resources/"
cat > "$data/applications/io.github.dobrianskyi.VocabularyTrainer.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=VocabularyTrainer
Comment=Practice English with sentences from subtitles
Exec=env "VT_ASSETS=$base/resources" "$base/bin/vocabulary-trainer"
Icon=accessories-dictionary
Categories=Education;Languages;
Terminal=false
EOF
