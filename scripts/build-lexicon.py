"""Build offline lookup tables from RivPlayer and OpenCorpora (pymorphy3)."""
import gzip
import re
import sqlite3
import sys
from pathlib import Path


assets = Path(__file__).resolve().parents[1] / 'assets'
source = Path(sys.argv[1])
readings = {}
for line in source.with_name('study-ipa.tsv').read_text().splitlines():
    word, pos, ipa, _ = line.split('\t')
    readings[word, pos] = ipa
words = set()
with gzip.open(assets / 'senses.tsv.gz', 'wt') as out:
    for line in source.read_text().splitlines():
        word, pos, gloss, example = line.split('\t')
        ipa = readings.get((word, pos), readings.get((word, ''), '')) if pos != '=' else ''
        out.write(f'{word}\t{pos}\t{gloss}\t{example}\t{ipa}\n')
        words.update(re.findall('[а-яё]+', gloss.lower().replace('\u0301', '')))
if '--senses-only' in sys.argv:
    sys.exit(0)
import pymorphy3
db = sqlite3.connect(f'file:{assets}/examples.sqlite3?mode=ro', uri=True)
for ru, in db.execute('SELECT c1 FROM examples_content'):
    words.update(re.findall('[а-яё]+', ru.lower()))
morph = pymorphy3.MorphAnalyzer()
with gzip.open(assets / 'ru-lemmas.tsv.gz', 'wt') as out:
    for word in sorted(words):
        lemmas = {p.normal_form.replace('ё', 'е') for p in morph.parse(word) if p.is_known}
        if len(lemmas) == 1:
            lemma = lemmas.pop()
            if lemma != word:
                out.write(f'{word}\t{lemma}\n')
