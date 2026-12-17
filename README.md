# VocabularyTrainer

Offline English vocabulary trainer for words saved from [RivPlayer](https://github.com/dobrianskyi/RivPlayer). Practice Russian-to-English production with sentences from your own videos, spaced repetition, and an Android client that stays in sync over the home network.

![Study screen](docs/screenshots/study.png)

## Studying

![Answered card with predicted intervals](docs/screenshots/rating.png)

- **Anki-compatible FSRS-6 scheduling.** The model is checked against the exact Rust dependency used by Anki 26.09.5. Default learning steps are 1m / 10m, relearning is 10m; subsequent intervals come from FSRS at 90% desired retention. Review intervals use whole study days and Anki's fuzz bounds. The study day starts at 04:00 local time.
- **Four permanent grades:** Again → Hard → Good → Easy. Again means recall failed; Hard means a correct answer recalled with difficulty. Each button previews its interval. No grade is silently changed. Learning steps can be shown up to 20 minutes early only after other due cards are finished.
- **Learn Ahead** is configurable in Settings: Off (strict, default), 2, 5 or 20 minutes. Early learning steps are shown only when the ordinary queue is empty; review cards are never brought forward. Study shows the remaining wait for the next step.
- **Study overview** shows new admissions, learning cards and reviews. The forecast counts scheduled reviews in the active direction on days +1, +3 and +7, excluding new cards and short steps. +5 raises both limits for this study day.
- **Repeat · No stats** revisits today's answered cards once per direction, including extra batches. Choose all, any Again, any Again/Hard or first rated today. Revealing and advancing do not add views, reviews or FSRS changes.
- **Undo** restores the last word grade and its previous schedule for up to ten minutes, until the next sync commits a snapshot. Automatic sync waits 30 seconds after grading; manual sync and closing can publish sooner.
- **Improve** opens the sentence editor from a leech warning or Statistics. Associations and optional extra bilingual examples are local to this device and appear after revealing the answer. The main practice sentence and its translation sync.
- **Anki-style statistics.** Every answer, including Again, is counted. Today, review calendar, review counts and time, future due and daily load, card states, intervals, FSRS stability/difficulty/retrievability, hourly success, answer buttons, retention and additions have separate sections. Filter by direction, all word cards or grammar; select month, quarter, year or all history. Each card also exposes its review history.
- **Honest historical data.** Old immutable review records are preserved. Missing durations and creation dates remain unavailable; legacy review types are explicitly marked as inferred. See [the compatibility notes](docs/anki-compatibility.md).
- **Production first.** Russian prompt → English answer, reversible to English → Russian. One note per word and meaning, with independent directional schedules, practice sentences, video context, extra examples, pronunciation and frequency bands.
- **Discover words** at your pace, speaking drills for grammar, per-word priority and pause. Initial encounters and short learning retries do not inflate long-term retention.

## Vocabulary coverage

Discover samples the 20,000-entry word list band by band. The list follows the Oxford 3000/5000 levels, by frequency inside each level, and the bands are those levels: A1, A2, B1, B2, C1, then C2 and rarer words in 13 parts of about 1,000 (C2 · 1 … C2 · 13). Inside a band the words come in a fixed pseudo-random order (an FNV hash of the word), so whatever has been answered is a random sample of that band; after 50 answers in a band Discover moves to the next one, and **Keep sampling** or the **Band** selector continues any band. Names and damaged subtitle fragments are skipped and left out of every denominator. The arrows above the card go back through earlier answers, so a wrong mark can be changed (a word marked known after all pauses its unreviewed card). Existing saved words count as learning; marked-known self-assessments and review-based knowledge are separate. A missing offline definition can be marked for learning and completed later from **Word coverage**, without creating a blank card or claiming mastery.

**Check my known words** in Discover is a quick test of up to 10 earlier “I know it” answers in the active direction (never-checked and oldest first): prompt, answer, then *Remembered* or *Didn't remember*. It creates no card for remembered words; a word that was not remembered becomes a “learn” answer with a study card, exactly like Discover's Learn button. Spot-check results are stored only on this device (`known_checks`, not synchronized); the resulting Learn answers and cards do sync.

Statistics opens with a vocabulary estimate: “≈ X words known (95%: A–B), based on N checked words in M bands”. It uses the active practice direction only (Russian → English recall and English → Russian recognition are never merged). In each band, the checked words are those with a Discover answer in that direction or a card reviewed in it; known words among them are reviewed words weighted by their current predicted recall, spot-check-confirmed answers, and the other “I know it” answers weighted by the band's spot checks, (remembered + 4) / (checked + 5) — 80% before any check. Band estimate = band size × known share with a Wilson 95% interval; band intervals are combined in quadrature. Bands with fewer than 10 checked words get no guess: only their individually known words are added, so the total is a lower bound until every band is sampled.

Word coverage counts each spelling once across directions and meanings. Review confirmation requires independent correct answers on two separate study days since the last miss and completion of learning. Likely remembered means confirmed and either a memory stability of at least 21 days or at least 90% current predicted recall, so a word does not flip around its due date. Only reviewed meaning/direction pairs are used — the weakest of them decides — and an unreviewed direction or extra meaning does not count against a word. Words with Learn pressed or a saved card but no review yet are shown as **Queued (new)**, not as learning. The expected recall estimate sums these probabilities once per word; no probability is invented for self-reported knowledge. Recognised unambiguous verb inflections are grouped under their headword; other inflections and independently meaningful ambiguous forms may remain separate. Anki card statistics remain separate below the word-level summary.

## Dictionary cards

Click or tap any English word to open its dictionary card: parts of speech, Russian meanings, examples. The gold star adds exactly that sense to study, and pressing it again takes it out (the card is paused, its history kept); its examples stay clickable, so you can drill down word by word.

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

**Phrasal verbs** (Menu → Library): about 480 common ones by level, each with examples. On a Russian-to-English card, synonyms that are not the answer are named (Another word, not: yell). A Good or Easy after unusually long thinking counts as one grade lower, so the word returns sooner. Study shows Today n/goal and the days in a row; Settings has the daily goal and text size; on a phone a swipe left grades Again, right Good.

**Dictionary** — the search bar next to Menu, always on screen (on a phone it replaces the page title) — looks words up in both directions: type an English word (an inflected form such as *went* opens *go*) or a Russian one in any form (*собаки* finds *dog*), and see the pronunciation, meanings, verb forms, examples and the word in other tenses; the star adds a meaning to the end of the new-card queue, the 1 icon beside it to the front, and tapping the filled 1 returns it to the normal queue (Add word has a Study first option too). Every tense name opens a detailed explanation: form, when it is used, what it stresses, how it differs from its neighbours and the typical mistake of Russian speakers.

Word cards use hand-written word-for-word bilingual examples for every one of the 20,000 list entries (function words have separate explanations); rules, checks and rebuild steps are in [docs/dictionary.md](docs/dictionary.md). Damaged subtitle fragments are excluded from vocabulary estimates. Earlier explicit learning requests gain cards automatically when their definitions become available. Verb entries show the base form, past tense, past participle, third-person singular and -ing form, with irregular and regional variants.

Study has no frequency goal: as in Anki, new cards are introduced by priority and then in the order they were added, so imported video words and Discover words are not held back by rank. Detailed coverage is available in Statistics. The 20,000-entry list combines the Oxford levels, the pinned OpenSubtitles source and general-English frequency, sums recognised verb forms, and keeps ambiguous independent words separate; the heuristic is not a complete linguistic analysis. Words without an example remain usable as word pairs. Saved examples, cards and review history synchronize between updated desktop and Android clients. Add word also accepts a manual meaning, optional part of speech and an optional bilingual example.

Tense drills support a single selected topic, contrast pairs or mixed practice, with filters for statements, negatives and questions. There are 538 short situations: 384 for the 15 tenses (40 for each main tense, 10–30 for the rest) and 154 for eight constructions Russian has no direct equivalent for (passive, gerund or infinitive, modal verbs, conditionals, used to, have something done, there is / there are, it is / it takes), each showing one purpose with the simplest words. Tenses and constructions can also be practised as two mixed groups. A base set of three key examples per topic (statement, negative, question) is learnt first; every topic explains what the tense is for and what it emphasises (rules in [docs/grammar.md](docs/grammar.md)). Due exercises precede introductions, and new topics are sampled independently of their bank size. Switching examples retains admitted reviews. English-to-Russian grammar uses separate `en-ru::` prompt/topic keys, while old unsplit history remains on the original side. Extra drills are available after a focused queue is up to date; they do not modify schedules or count as independent recall evidence. Statistics show per-direction topic and sentence-type coverage, due counts, Again counts and current recall confirmation across separate study days.

All dictionaries (meanings, pronunciation with a Russian-letter reading, the frequency list, verb forms, Russian lemmas and the authored bilingual examples) are kept as editable TSV sources. At build time, `build.rs` runs `scripts/build-dictionary-db.py` to produce one read-only SQLite dictionary (about 50 MB, 12 MB packed) that the desktop and Android apps carry and unpack once per version into their data folder as `dictionary-<version>.sqlite3`; RivPlayer ships the same file. It is reference data, separate from the user library: saved cards and review history stay in `trainer.sqlite3` and sync as before. Dictionary senses carry no Tatoeba/WordNet sentences; every example is an authored pair with its translation. Python 3 is required at build time.
