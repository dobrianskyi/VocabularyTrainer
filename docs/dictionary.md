# Example dictionary

`assets/authored-frequency-examples.tsv` holds the bilingual sentences shown on word cards: 62,678 pairs
for 19,934 of the 20,000 entries of `assets/english-frequency.txt`; the other 66 are function words explained in
`assets/frequency-glosses.tsv`. Personal names, places and brands (John, Google…)
were removed from the list itself (DROP in `scripts/build-frequency.py`). Every other entry has examples,
including common profanity and sexual vocabulary: learners meet them in films, so they get plain, neutral
sentences. Subtitle fragments, archaisms (thee, ere) and rare slurs were dropped from the list. `check-examples.py --coverage` must list nothing.

## The word list

`assets/english-frequency.txt` has 20,000 entries ordered by the Oxford 3000/5000: levels A1, A2, B1, B2 and C1
come first (`assets/oxford-levels.tsv`), then everything rarer (C2+). Words outside the Oxford lists get the
level their frequency falls in; frequency is the geometric mean of the subtitle rank (OpenSubtitles) and the
general-English rank (`assets/general-frequency.tsv.gz`, wordfreq), so neither film-only nor encyclopedic
words dominate. Inside a level words follow that frequency; a word gets the easier of its Oxford level and its frequency level, so very frequent words (an, sir, kid) are not held back. Everyday spoken words the bilingual dictionary lacks (okay, gonna, mr) are added from `assets/frequency-glosses.tsv`; common nouns that are also film character names (jack, frank, robin) have their subtitle count cut. The app shows the levels as bands. Each entry's level is in
`assets/frequency-levels.tsv`; candidates kept out on review (abbreviations, names, letter names, idiom-only
and archaic words, rare slurs) are in `assets/frequency-rejected.txt`. Rebuild with
`scripts/build-frequency.py` (and `scripts/build-general-frequency.py` when the dictionary changes).

## Format

Five non-empty tab-separated fields, no header:

```
word	part of speech	Russian meaning	English sentence.	Russian sentence.
```

- **Word** — spelled as in the frequency list.
- **Part of speech** — noun, verb, adjective, adverb, preposition, conjunction, pronoun, determiner,
  interjection, numeral, modal verb or phrasal verb.
- **Russian meaning** — what the card shows and highlights in the Russian sentence. Dictionary form;
  verbs with both aspects (`возвращать, вернуть`); up to three variants when grammar needs different
  words (`там, туда`); a short fixed phrase when there is no single word (`всё равно`, `окружающая среда`).
  One of the variants must occur in the Russian sentence.
- The first row of a word is its main meaning: three examples for it, two for each further common meaning.

## Rules for a pair

1. **Word for word.** Every English word is translated by one Russian word in its place, with the same
   tense and number. A sentence that needs paraphrasing or contains an idiom is replaced, not paraphrased:
   *What time is it?* and *Can you give me a hand?* are not used. Only shifts without which there is no
   Russian sentence are allowed (articles, cases, word order, *мне нравится*, *у меня есть*, *мне нужен*).
2. **Reverse check.** Translating the Russian sentence back must give the same English word.
3. **Natural and correct** on both sides: «сюда/туда» for direction, no tautology («верни назад»),
   no added or lost meaning, no calques.
4. **Simple.** At most ten English words; the other words come from levels A1–B1 of the list (the first
   3,346 entries) or are not rarer than the word itself.
5. **The real meaning.** A meaning is never changed to differ from a synonym (environment is
   «окружающая среда», not «природа»). Synonyms may share a meaning, but one Russian sentence must never
   lead to two different English sentences.

## Tense examples

`assets/tense-examples.tsv` shows the main meaning of every A1–C1 word in the tenses that matter most: Past Simple
(`past`), Present Continuous now (`now`), Present Perfect (`perfect`), Past Continuous (`pastcont`), will
(`will`), be going to (`goingto`), Present Continuous for an arrangement (`arrange`), and sometimes Past Perfect
(`pastperf`) or Present Perfect Continuous (`perfcont`). Only tenses natural for the word are used (no continuous
forms of know, like, want), 4–8 per word, and at least one negative and one question per word. Eight fields:

```
word	part of speech	Russian meaning	tense	English sentence.	Russian sentence.	why	kind
```

`kind` is statement, negative (not / n't / never; Russian не / нет / никогда) or question (ends with ?).

The Russian sentence carries a cue that makes the tense recoverable (уже, только что, сейчас, когда…, собираюсь,
завтра в шесть), and `why` is one short Russian line about this sentence: what decides the tense and what the
nearest other tense would mean. The meaning may add the other aspect (готовить, приготовить) but must share a
variant with the word's meaning in the dictionary. A study card walks through its examples: after Hard, Good or
Easy it moves to another authored or tense sentence (Again keeps the sentence); the answer shows the tense, the
sentence type and the reason. The type is chosen by a decaying count of the types shown lately on this device
(about the last 50, table `example_mix`): the next card brings the type furthest below its share of 60%
statements, 20% negatives and 20% questions; inside a type the card walks its sentences in turn (`example_turns`). Sentences from videos or written by the user are never replaced. Check with
`scripts/check-tense-examples.py`.

## Checking and rebuilding

```
python3 -I scripts/check-examples.py            # summary; non-zero exit on errors
python3 -I scripts/check-examples.py --list     # every problem with its line
python3 -I scripts/check-examples.py --coverage # list entries still without examples
```

Plain `python3` sees exactly the Russian form table the app uses for highlighting. With `pymorphy3`
installed the check also recognises forms of new words that are not yet in the table. After editing
the dictionary, rebuild the table so the app highlights the new meanings:

```
python scripts/build-ru-lemmas.py   # needs pymorphy3 and pymorphy3-dicts-ru
```

The table (`assets/ru-lemmas.tsv.gz`) holds the full OpenCorpora paradigms of every Russian word used in
the dictionaries, including ambiguous and hyphenated forms. `build.rs` turns the TSV files into the
read-only SQLite database embedded in the desktop and Android builds; unit tests use
`tests/fixtures/authored-examples.tsv` instead, so they do not depend on dictionary edits.

The frequency list is rebuilt with `scripts/build-frequency.py` from the pinned OpenSubtitles source
named in `assets/frequency-notice.txt`; its curation (dropped fragments, folded plurals and verb forms)
is listed in the script.

## Known limitations

- About 1,700 pairs of synonyms share a Russian meaning (shout/yell — «кричать»). Their sentences differ,
  but a Russian-to-English card does not say which synonym is expected.
- The rare end of the list sometimes has two examples per meaning and more formal vocabulary.

## Phrasal verbs

`assets/phrasal-verbs.tsv` lists about 480 common phrasal verbs (phrase, level a1–c1, main meaning) and
`assets/phrasal-examples.tsv` gives each three examples in the authored format (part of speech `phrasal verb`;
the particle stays right after the verb, the verb in any form). Check with
`scripts/check-examples.py --file assets/phrasal-examples.tsv`. They open from Menu → Phrasal verbs, by level,
and are found by the dictionary search.

## Answer time

Each graded review stores `timing` in its log (src/timing.rs): `think_ms` from the prompt to Show answer,
`answer_ms` from the answer to the grade, `active_ms` (their sum), `wall_ms` (clock time) and two flags:
`focus_lost` (the app was left, minimised or the screen went off; that time is not counted) and `idle_capped` (a
pause without any input longer than a minute counted as one minute). `duration_ms`, the Anki-style answer time,
is now the attentive time capped at 60 s. A Good or Easy answer after thinking more than 2.5 × the learner's usual time (the median of the last 200 Good/Easy answers, at least 12 s) counts one grade lower (`hesitant`, with the pressed grade in `chosen`), so a word one hesitates on comes back sooner; answers with a pause away from the app or a long idle stretch are left alone.

## The dictionary database

`scripts/build-dictionary-db.py OUTPUT.sqlite3.gz [AUTHORED_TSV]` turns the sources into one read-only SQLite
file (tables `senses`, `forms`, `pronunciation`, `frequency`, `frequency_aliases`, `glosses`, `verb_forms`,
`ru_lemmas`, `examples`, `tense_examples` and the dictionary-page search tables `dict_words`, `ru_variants`,
`ru_search`; the script's docstring describes each). Russian forms and pronunciations are looked up by index when
needed, and the search tables are prebuilt, so the app loads neither at start. It also writes `OUTPUT.sqlite3.gz.version`, a hash of
the contents. `build.rs` runs it for the apps (and with `tests/fixtures/authored-examples.tsv` for unit tests);
the app unpacks the file into its data folder when the version changes. `pronunciation.ru` is the Russian-letter
reading shown after the IPA (/həˈləʊ/ · хэло́у); it is shown only when its IPA is the one displayed. RivPlayer
copies the same packed file with its `scripts/update-dictionary.sh`.
