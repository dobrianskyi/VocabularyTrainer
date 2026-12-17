#!/usr/bin/env python3
"""Build assets/general-frequency.tsv.gz: how often each dictionary headword
occurs in general English, with all its forms summed (run → runs, ran, running).

Usage: python scripts/build-general-frequency.py   (needs wordfreq 3)
scripts/build-frequency.py combines this with the subtitle counts, so the list
is not dominated by film-only words. Rerun only when the dictionary changes.
Values are occurrences per billion words (wordfreq 'en', the blend of
Wikipedia, books, web text, subtitles and social media).
"""
import collections
import gzip
import re
from pathlib import Path

from importlib.metadata import version

from wordfreq import word_frequency

wordfreq_version = version('wordfreq')

assets = Path(__file__).resolve().parents[1] / 'assets'
parts = collections.defaultdict(set)
forms = collections.defaultdict(set)
with gzip.open(assets / 'senses.tsv.gz', 'rt', encoding='utf-8') as stream:
    for line in stream:
        f = line.rstrip('\n').split('\t')
        if len(f) < 3:
            continue
        if f[1] == '=':
            forms[f[2]].add(f[0])
        else:
            parts[f[0]].add(f[1])
# Glossed spoken words that build-frequency.py lists (okay, gonna, mr) count too.
for line in (assets / 'frequency-glosses.tsv').read_text(encoding='utf-8').splitlines():
    cells = line.split('\t')
    if len(cells) > 1 and cells[1] not in ('artifact', 'contraction form'):
        parts[cells[0]].add(cells[1])
for line in (assets / 'verb-forms.tsv').read_text(encoding='utf-8').splitlines():
    cells = line.split('\t')
    for cell in cells[1:5]:
        for form in cell.split(' / '):
            if re.fullmatch('[a-z]+', form):
                forms[cells[0]].add(form)


def regular(word, tags):
    out = set()
    if 'noun' in tags or 'verb' in tags:
        if word.endswith('y') and word[-2:-1] not in set('aeiou'):
            out.add(word[:-1] + 'ies')
        elif word.endswith(('s', 'sh', 'ch', 'x', 'z')):
            out.add(word + 'es')
        else:
            out.add(word + 's')
    if 'verb' in tags:
        stem = word[:-1] if word.endswith('e') and not word.endswith(('ee', 'ye', 'oe')) else word
        out |= {stem + 'ing', (word + 'd') if word.endswith('e') else (word[:-1] + 'ied') if word.endswith('y') and word[-2:-1] not in set('aeiou') else word + 'ed'}
    # A form that is its own headword (lead → leads is fine, but news is not new+s) is not added.
    return {f for f in out if f not in parts or f in forms[word]}


rows = []
for word, tags in parts.items():
    if not re.fullmatch('[a-z]+', word) or not (tags - {'proper noun', 'abbreviation', 'symbol'}):
        continue
    total = sum(word_frequency(f, 'en') for f in {word} | forms[word] | regular(word, tags))
    per_billion = round(total * 1e9)
    if per_billion > 0:
        rows.append((word, per_billion))
rows.sort(key=lambda r: (-r[1], r[0]))
data = ''.join(f'{w}\t{n}\n' for w, n in rows)
(assets / 'general-frequency.tsv.gz').write_bytes(gzip.compress(data.encode(), mtime=0))
print(f'wordfreq {wordfreq_version}: {len(rows)} headwords')