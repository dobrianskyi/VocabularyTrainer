#!/usr/bin/env python3
"""Build assets/ru-lemmas.tsv.gz: Russian word form -> dictionary form.

Usage: python scripts/build-ru-lemmas.py [EXTRA.tsv...]   (needs pymorphy3 + pymorphy3-dicts-ru)
Extra TSV files (e.g. draft batches) add their Russian words too.

Every Russian word of the bundled dictionary glosses (senses.tsv.gz) and of
the authored examples is parsed with OpenCorpora (pymorphy3); for each of its
possible dictionary forms the complete paradigm is written. Ambiguous forms
keep all their lemmas (one line per lemma: «моя» -> мой and мыть), so the
highlighter can match a meaning in any inflected form.
"""
import gzip
import re
import sys
from pathlib import Path

import pymorphy3

assets = Path(__file__).resolve().parents[1] / 'assets'
words = set()
with gzip.open(assets / 'senses.tsv.gz', 'rt', encoding='utf-8') as stream:
    for line in stream:
        fields = line.split('\t')
        if len(fields) > 2 and fields[1] != '=':
            words.update(re.findall('[а-яё]+', fields[2].lower().replace('́', '')))
WORD = '[а-яё]+(?:-[а-яё]+)*'      # hyphenated words stay whole: северо-запад
# Meaning fields of the authored examples: words the highlighter must find.
# Their paradigm is taken even when OpenCorpora only predicts it (термосумка).
meanings = set()
sources = ['authored-frequency-examples.tsv', 'lesson-examples.tsv', 'frequency-glosses.tsv', 'tense-examples.tsv', 'phrasal-examples.tsv']
for path in [assets / name for name in sources if (assets / name).is_file()] + [Path(p) for p in sys.argv[1:]]:
    text = path.read_text(encoding='utf-8').lower()
    words.update(re.findall(WORD, text))
    for line in text.splitlines():
        fields = line.split('\t')
        if len(fields) >= 4:
            # Meaning column: 3rd in the 5- and 7-field files, 2nd in lesson-examples.
            meanings.update(re.findall(WORD, fields[2] if len(fields) in (5, 7, 8) else fields[1]))
words |= meanings
morph = pymorphy3.MorphAnalyzer()
pairs = set()
seen = set()
for word in sorted(words):
    for parse in morph.parse(word):
        if not parse.is_known:
            # Predicted paradigms only for meaning words, linked to the
            # meaning word itself (pymorphy may guess «самоволк» for «самоволка»).
            forms = {f.word.replace('ё', 'е') for f in parse.lexeme}
            target = word.replace('ё', 'е')
            if word in meanings and target in forms:
                pairs.update((form, target) for form in forms if form != target)
            continue
        lemma = parse.normal_form.replace('ё', 'е')
        key = (parse.normal_form, parse.tag.POS)   # лён ≠ лен: keep ё in the key
        if key in seen:
            continue
        seen.add(key)
        for form in parse.lexeme:
            text = form.word.replace('ё', 'е')
            if text != lemma:
                pairs.add((text, lemma))
with gzip.open(assets / 'ru-lemmas.tsv.gz', 'wt', encoding='utf-8', compresslevel=9) as out:
    for form, lemma in sorted(pairs):
        out.write(f'{form}\t{lemma}\n')
print('source words:', len(words), 'lemmas:', len(seen), 'form pairs:', len(pairs))
