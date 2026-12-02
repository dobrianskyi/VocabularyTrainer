# VocabularyTrainer

Offline English vocabulary trainer for words saved from [RivPlayer](https://github.com/dobrianskyi/RivPlayer). Practice Russian-to-English production with sentences from your own videos, spaced repetition, and an Android client that stays in sync over the home network.

![Study screen](docs/screenshots/study.png)

## Studying

![Answered card with predicted intervals](docs/screenshots/rating.png)

- **FSRS-7 scheduling.** Every grade updates a per-card memory (stability, difficulty, fast stability). Short intraday steps (5–10 minutes) drill a fresh or missed word the same day; graduated cards spread over days with deterministic fuzz, so batches never pile onto one date.
- **Honest grades.** Each button previews its interval (*Again · 5m*, *Good · 1d*) with a Russian anchor. Easy stays hidden until a card graduates. A hinted answer is scheduled as Hard — a hint can never buy a long interval.
- **True retention stats.** 30-day recall rate, 7/30-day forecast, stuck words (4+ fails), daily quotas — instead of vibes.
- **Production first.** Russian prompt → English answer, reversible to English → Russian. One card per word *and* meaning, with practice sentences, video context, extra examples, pronunciation and frequency bands.
- **Discover words** at your pace with a visible daily quota, **speaking drills** for grammar, per-word priority and pause.

## Dictionary cards

Click or tap any English word to open its dictionary card: parts of speech, Russian meanings, examples. The gold star adds exactly that sense to study; its examples stay clickable, so you can drill down word by word.

![Dictionary card with add-to-study stars](docs/screenshots/word-card.png)

## Sync with Android

Both clients practise from their own SQLite database and merge through `VocabularyTrainer/library.json` on a household SMB share — reviews, FSRS states, plans and settings travel both ways. See [SYNC.md](SYNC.md) for the exchange format. The [Android client](../VocabularyTrainerAndroid) shares the same Rust core.

## RivPlayer import

Hover an English word in RivPlayer, right-click to save it with the subtitle line, then **Import from RivPlayer** here. The trainer picks a practice sentence with understandable vocabulary, translates missing lines locally (Mozilla Bergamot) and enriches the card with examples.

## Install on Arch Linux x86_64

Install a release package as your regular user (from the project directory):

```sh
sudo pacman -U dist/vocabulary-trainer-*-x86_64.pkg.tar.zst
```

## Build from source

Building requires Rust 1.95 or newer.

```sh
cargo build --release --locked
./target/release/vocabulary-trainer
```

For a local Arch package (needs `base-devel`):

```sh
./scripts/build-arch-package.sh
```

Packages go to `dist/`. For day-to-day development without packaging:

```sh
./install.sh
```

Desktop sync runs at startup, after changes, periodically while open and on exit if work is pending. The menu action and `vocabulary-trainer --sync` use the same protocol. Set `VT_SYNC_DISABLED=1` to run offline.
