#!/usr/bin/env python3
"""Build the read-only dictionary database shared by VocabularyTrainer
(desktop and Android) and RivPlayer from the project's sources.

Usage: build-dictionary-db.py OUTPUT.sqlite3.gz [AUTHORED_TSV]
Writes a gzip-compressed SQLite file and OUTPUT.version (a hash of the
contents; the apps unpack a new file only when it changes). AUTHORED_TSV
defaults to assets/authored-frequency-examples.tsv; unit tests pass a small
fixture so they do not depend on the dictionary being rewritten.

Tables (all text is UTF-8):
  senses(id, word, pos, meaning, ipa)       FreeDict/WikDict meanings, file order
  forms(form, lemma)                        explicit inflected forms
  pronunciation(word, ipa, ru)              IPA and a Russian-letter reading
  frequency(rank, word)                     learner frequency list (1 = most frequent)
  frequency_aliases(form, base)             forms counted under a list headword
  glosses(id, word, pos, meaning, en, ru)   authored meanings of function words
  verb_forms(id, verb, past, participle, third, ing, note)   a verb may have two rows (lie)
  ru_lemmas(form, lemma)                    Russian form -> lemma, for highlighting
  examples(id, word, pos, meaning, en, ru, source)
                                            source 0 authored, 1 lesson, 2 glosses
Dictionary examples from Tatoeba/WordNet are not included: every example is an
authored bilingual pair."""
import csv
import gzip
import hashlib
import os
import sqlite3
import sys
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parents[1]
assets = root / 'assets'
out = Path(sys.argv[1])
authored = Path(sys.argv[2]) if len(sys.argv) > 2 else assets / 'authored-frequency-examples.tsv'


def rows(path, fields=None, packed=False):
    opener = gzip.open if packed else open
    with opener(path, 'rt', encoding='utf-8', newline='') as f:
        for number, row in enumerate(csv.reader(f, delimiter='\t', quoting=csv.QUOTE_NONE), 1):
            if fields is not None and len(row) != fields:
                raise ValueError(f'{path.name}:{number}: expected {fields} fields, got {len(row)}')
            yield number, row


with tempfile.TemporaryDirectory() as tmp:
    path = Path(tmp) / 'dictionary.sqlite3'
    db = sqlite3.connect(path)
    db.executescript('''
        PRAGMA page_size = 4096;
        PRAGMA journal_mode = OFF;
        CREATE TABLE senses (id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            meaning TEXT NOT NULL, ipa TEXT NOT NULL);
        CREATE TABLE forms (form TEXT PRIMARY KEY, lemma TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE pronunciation (word TEXT PRIMARY KEY, ipa TEXT NOT NULL, ru TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE frequency (rank INTEGER PRIMARY KEY, word TEXT NOT NULL UNIQUE);
        CREATE TABLE frequency_aliases (form TEXT PRIMARY KEY, base TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE glosses (id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            meaning TEXT NOT NULL, en TEXT NOT NULL, ru TEXT NOT NULL);
        CREATE TABLE verb_forms (id INTEGER PRIMARY KEY, verb TEXT NOT NULL, past TEXT NOT NULL,
            participle TEXT NOT NULL, third TEXT NOT NULL, ing TEXT NOT NULL, note TEXT NOT NULL);
        CREATE TABLE ru_lemmas (form TEXT NOT NULL, lemma TEXT NOT NULL, PRIMARY KEY(form, lemma)) WITHOUT ROWID;
        CREATE TABLE examples (id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            meaning TEXT NOT NULL, en TEXT NOT NULL, ru TEXT NOT NULL,
            source INTEGER NOT NULL CHECK(source IN (0,1,2)));
    ''')
    forms = {}
    for n, row in rows(assets / 'senses.tsv.gz', packed=True):
        if len(row) < 3:
            raise ValueError(f'senses.tsv.gz:{n}: expected at least 3 fields')
        word, pos, meaning = row[:3]
        if pos == '=':
            forms[word] = meaning   # the last row wins, as in the former loader
        else:
            ipa = row[4] if len(row) > 4 else ''
            db.execute('INSERT INTO senses(word,pos,meaning,ipa) VALUES(?,?,?,?)', (word, pos, meaning, ipa))
    db.executemany('INSERT INTO forms VALUES(?,?)', forms.items())
    for n, row in rows(assets / 'pronunciation.tsv.gz', 2, packed=True):
        ipa, _, ru = row[1].partition(' · ')
        db.execute('INSERT OR IGNORE INTO pronunciation VALUES(?,?,?)', (row[0], ipa, ru))
    words = (assets / 'english-frequency.txt').read_text(encoding='utf-8').split()
    db.executemany('INSERT INTO frequency VALUES(?,?)', enumerate(words, 1))
    db.executemany('INSERT INTO frequency_aliases VALUES(?,?)',
                   (row for _, row in rows(assets / 'frequency-verb-aliases.tsv', 2)))
    db.executemany('INSERT INTO glosses(word,pos,meaning,en,ru) VALUES(?,?,?,?,?)',
                   (row for _, row in rows(assets / 'frequency-glosses.tsv', 5)))
    db.executemany('INSERT INTO verb_forms(verb,past,participle,third,ing,note) VALUES(?,?,?,?,?,?)',
                   (row + [''] * (6 - len(row)) for _, row in rows(assets / 'verb-forms.tsv')))
    db.executemany('INSERT OR IGNORE INTO ru_lemmas VALUES(?,?)',
                   (row for _, row in rows(assets / 'ru-lemmas.tsv.gz', 2, packed=True)))
    for source_path, source, fields in [(authored, 0, 5),
                                         (assets / 'lesson-examples.tsv', 1, 4),
                                         (assets / 'frequency-glosses.tsv', 2, 5)]:
        for n, row in rows(source_path, fields):
            if any(not x.strip() for x in row):
                raise ValueError(f'{source_path.name}:{n}: empty field')
            if source == 1:
                word, meaning, en, ru = row
                pos = ''
            else:
                word, pos, meaning, en, ru = row
                if pos == 'artifact':
                    continue
            db.execute('INSERT INTO examples(word,pos,meaning,en,ru,source) VALUES(?,?,?,?,?,?)',
                       (word, pos, meaning, en, ru, source))
    db.executescript('''
        CREATE INDEX senses_word ON senses(word);
        CREATE INDEX examples_word ON examples(word COLLATE NOCASE, source, id);
        ANALYZE;
    ''')
    if db.execute('PRAGMA integrity_check').fetchone()[0] != 'ok':
        raise RuntimeError('Invalid dictionary database')
    db.commit()
    db.execute('VACUUM')
    db.close()
    data = path.read_bytes()
    version = hashlib.sha256(data).hexdigest()[:16]
    # mtime=0 keeps the archive byte-identical for identical contents.
    packed = gzip.compress(data, compresslevel=9, mtime=0)
    tmp_out = out.with_name(out.name + '.tmp')
    tmp_out.write_bytes(packed)
    os.replace(tmp_out, out)
    out.with_name(out.name + '.version').write_text(version)
    print(f'dictionary {version}: {len(data) / 1e6:.1f} MB, packed {len(packed) / 1e6:.1f} MB')
