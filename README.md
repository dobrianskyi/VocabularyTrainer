# VocabularyTrainer

Offline English vocabulary trainer for words saved from [RivPlayer](https://github.com/dobrianskyi/RivPlayer). Practice Russian-to-English production with sentences from your own videos, spaced repetition, and an Android client that stays in sync over the home network.

![Study screen](docs/screenshots/study.png)

## Studying

![Answered card with predicted intervals](docs/screenshots/rating.png)

- **Anki-compatible FSRS-6 scheduling.** The model is checked against the exact Rust dependency used by Anki 26.09.5. Default learning steps are 1m / 10m, relearning is 10m; subsequent intervals come from FSRS at 90% desired retention. Review intervals use whole study days and Anki's fuzz bounds. The study day starts at 04:00 local time.
- **Four permanent grades:** Again → Hard → Good → Easy. Again means recall failed; Hard means a correct answer recalled with difficulty. Each button previews its interval. No grade is silently changed. Learning steps can be shown up to 20 minutes early only after other due cards are finished.
- **Anki-style statistics.** Every answer, including Again, is counted. Today, review calendar, review counts and time, future due and daily load, card states, intervals, FSRS stability/difficulty/retrievability, hourly success, answer buttons, retention and additions have separate sections. Filter by direction, all word cards or grammar; select month, quarter, year or all history. Each card also exposes its review history.
- **Honest historical data.** Old immutable review records are preserved. Missing durations and creation dates remain unavailable; legacy review types are explicitly marked as inferred. See [the compatibility notes](docs/anki-compatibility.md).
- **Production first.** Russian prompt → English answer, reversible to English → Russian. One note per word and meaning, with independent directional schedules, practice sentences, video context, extra examples, pronunciation and frequency bands.
- **Discover words** at your pace, speaking drills for grammar, per-word priority and pause. Initial encounters and short learning retries do not inflate long-term retention.

## Vocabulary coverage

Discover can assess the 10,243-entry frequency list in rank order, including entries without authored sentences. Existing saved words count as learning; marked-known self-assessments and review-based knowledge are separate. A missing offline definition can be marked for learning and completed later from **Word coverage**, without creating a blank card or claiming mastery.

Word coverage counts each spelling once across directions and meanings. Review confirmation requires independent correct answers on two separate study days since the last miss and completion of learning. Likely remembered means at least 90% current predicted recall. For multiple studied meanings/directions the weakest result is used; untested directions are not inferred. The expected recall estimate sums these probabilities once per word; no probability is invented for self-reported knowledge. Recognised unambiguous verb inflections are grouped under their headword; other inflections and independently meaningful ambiguous forms may remain separate. Anki card statistics remain separate below the word-level summary.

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

Word cards use hand-written word-for-word bilingual examples for 9,870 of the 10,243 frequency entries; rules, checks and rebuild steps are in [docs/dictionary.md](docs/dictionary.md). Damaged subtitle fragments are excluded from vocabulary estimates. Earlier explicit learning requests gain cards automatically when their definitions become available. Verb entries show the base form, past tense, past participle, third-person singular and -ing form, with irregular and regional variants.

Study has no frequency goal: imported and explicitly added words enter the normal review queue regardless of rank. Detailed coverage is available in Statistics. The 10,243-entry list uses the pinned OpenSubtitles source, sums recognised verb forms, and keeps ambiguous independent words separate; the heuristic is not a complete linguistic analysis. Words without an example remain usable as word pairs. Saved examples, cards and review history synchronize between updated desktop and Android clients. Add word also accepts a manual meaning, optional part of speech and an optional bilingual example.

Tense drills support a single selected topic, contrast pairs or mixed practice, with filters for statements, negatives and questions. There are 1,094 hand-written situations; the five main tenses have 206 each, the rarer topics 4–10. Due exercises precede introductions, and new topics are sampled independently of their bank size. Switching examples retains admitted reviews. English-to-Russian grammar uses separate `en-ru::` prompt/topic keys, while old unsplit history remains on the original side. Extra drills are available after a focused queue is up to date; they do not modify schedules or count as independent recall evidence. Statistics show per-direction topic and sentence-type coverage, due counts, Again counts and current recall confirmation across separate study days.

Bilingual examples are kept as editable TSV files. At build time, `build.rs` runs `scripts/build-example-db.py` to generate a read-only indexed SQLite database embedded in both applications. Saved card examples and review history remain in the user library and sync as before. Python 3 is required at build time.
