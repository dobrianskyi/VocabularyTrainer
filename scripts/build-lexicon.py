"""Build the offline English dictionary (senses.tsv.gz) from RivPlayer data."""
import gzip
import re
import sys
from pathlib import Path


assets = Path(__file__).resolve().parents[1] / 'assets'
source = Path(sys.argv[1])
readings = {}
for line in source.with_name('study-ipa.tsv').read_text().splitlines():
    word, pos, ipa, _ = line.split('\t')
    readings[word, pos] = ipa
with gzip.open(assets / 'senses.tsv.gz', 'wt') as out:
    for line in source.read_text().splitlines():
        word, pos, gloss, example = line.split('\t')
        ipa = readings.get((word, pos), readings.get((word, ''), '')) if pos != '=' else ''
        out.write(f'{word}\t{pos}\t{gloss}\t{example}\t{ipa}\n')
# Russian form -> lemma table: scripts/build-ru-lemmas.py
