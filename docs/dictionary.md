# Example dictionary

`assets/authored-frequency-examples.tsv` holds the bilingual sentences shown on word cards: 30,847 pairs
for 9,870 of the 10,099 entries of `assets/english-frequency.txt`. Function words are explained in
`assets/frequency-glosses.tsv` instead. Personal names, places and brands (John, Google…) were removed from
the list itself (DROP in `scripts/build-frequency.py`). About 230 entries are intentionally left without examples:
profanity and slurs, explicit sexual vocabulary, archaisms
(thee, thy, ere…), sounds and subtitle fragments, and words used almost only inside one idiom.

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
4. **Simple.** At most ten English words; the other words come from the first 2,000 of the list or are
   not rarer than the word itself.
5. **The real meaning.** A meaning is never changed to differ from a synonym (environment is
   «окружающая среда», not «природа»). Synonyms may share a meaning, but one Russian sentence must never
   lead to two different English sentences.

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

## The dictionary database

`scripts/build-dictionary-db.py OUTPUT.sqlite3.gz [AUTHORED_TSV]` turns the sources into one read-only SQLite
file (tables `senses`, `forms`, `pronunciation`, `frequency`, `frequency_aliases`, `glosses`, `verb_forms`,
`ru_lemmas`, `examples`; the script's docstring describes each). It also writes `OUTPUT.sqlite3.gz.version`, a hash of
the contents. `build.rs` runs it for the apps (and with `tests/fixtures/authored-examples.tsv` for unit tests);
the app unpacks the file into its data folder when the version changes. `pronunciation.ru` is the Russian-letter
reading shown after the IPA (/həˈləʊ/ · хэло́у); it is shown only when its IPA is the one displayed. RivPlayer
copies the same packed file with its `scripts/update-dictionary.sh`.
