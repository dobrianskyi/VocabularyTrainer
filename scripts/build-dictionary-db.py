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
  frequency(rank, word, level)              learner word list in Oxford order, CEFR level a1…c2
  frequency_aliases(form, base)             forms counted under a list headword
  glosses(id, word, pos, meaning, en, ru)   authored meanings of function words
  verb_forms(id, verb, past, participle, third, ing, note)   a verb may have two rows (lie)
  ru_lemmas(form, lemma)                    Russian form -> lemma, for highlighting
  tense_examples(id, word, pos, meaning, tense, en, ru, why, kind)
  phrasal_verbs(rank, phrase, level)        the phrasal-verb list (examples are authored rows)
  dict_words(key, word, rank, meaning)      dictionary-page words: rank and first meaning
  ru_variants(id, word, meaning, text, tokens, rank), ru_search(key, variant)
                                            Russian search: each meaning variant under every form of its words
                                            one sentence per key tense for a word's main meaning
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
        CREATE TABLE frequency (rank INTEGER PRIMARY KEY, word TEXT NOT NULL UNIQUE, level TEXT NOT NULL);
        CREATE TABLE frequency_aliases (form TEXT PRIMARY KEY, base TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE glosses (id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            meaning TEXT NOT NULL, en TEXT NOT NULL, ru TEXT NOT NULL);
        CREATE TABLE verb_forms (id INTEGER PRIMARY KEY, verb TEXT NOT NULL, past TEXT NOT NULL,
            participle TEXT NOT NULL, third TEXT NOT NULL, ing TEXT NOT NULL, note TEXT NOT NULL);
        CREATE TABLE ru_lemmas (form TEXT NOT NULL, lemma TEXT NOT NULL, PRIMARY KEY(form, lemma)) WITHOUT ROWID;
        CREATE TABLE tense_examples (id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            meaning TEXT NOT NULL, tense TEXT NOT NULL, en TEXT NOT NULL, ru TEXT NOT NULL, why TEXT NOT NULL,
            kind TEXT NOT NULL CHECK(kind IN ('statement','negative','question')));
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
    levels = dict(line.split('\t') for line in (assets / 'frequency-levels.tsv').read_text(encoding='utf-8').splitlines())
    db.executemany('INSERT INTO frequency VALUES(?,?,?)', ((i, w, levels[w]) for i, w in enumerate(words, 1)))
    db.executemany('INSERT INTO frequency_aliases VALUES(?,?)',
                   (row for _, row in rows(assets / 'frequency-verb-aliases.tsv', 2)))
    db.executemany('INSERT INTO glosses(word,pos,meaning,en,ru) VALUES(?,?,?,?,?)',
                   (row for _, row in rows(assets / 'frequency-glosses.tsv', 5)))
    db.executemany('INSERT INTO verb_forms(verb,past,participle,third,ing,note) VALUES(?,?,?,?,?,?)',
                   (row + [''] * (6 - len(row)) for _, row in rows(assets / 'verb-forms.tsv')))
    db.executemany('INSERT OR IGNORE INTO ru_lemmas VALUES(?,?)',
                   (row for _, row in rows(assets / 'ru-lemmas.tsv.gz', 2, packed=True)))
    phrasal_examples = assets / 'phrasal-examples.tsv'
    sources = [(authored, 0, 5)] + ([(phrasal_examples, 0, 5)] if phrasal_examples.is_file() and len(sys.argv) <= 2 else [])
    for source_path, source, fields in sources + [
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
    tense_file = assets / 'tense-examples.tsv'
    if tense_file.is_file():
        db.executemany('INSERT INTO tense_examples(word,pos,meaning,tense,en,ru,why,kind) VALUES(?,?,?,?,?,?,?,?)',
                       (row[:7] + [row[7] if len(row) > 7 else 'statement'] for _, row in rows(tense_file)))
    # Search tables of the dictionary page, built here so the app builds nothing
    # in memory: every word with its rank and first meaning, and every Russian
    # meaning variant with all dictionary forms of its words as keys.
    import re as _re
    def norm(s):
        return ' '.join(s.lower().replace('ё', 'е').replace('’', "'").replace('\u0301', '').split())
    lemmas = {}
    for form, lemma in db.execute('SELECT form, lemma FROM ru_lemmas'):
        lemmas.setdefault(form, set()).add(lemma)
    rank = {w: r for r, w in db.execute('SELECT rank, word FROM frequency')}
    # Phrasal verbs: their own list, ranked after the 20,000 words by level.
    db.execute('CREATE TABLE phrasal_verbs (rank INTEGER PRIMARY KEY, phrase TEXT NOT NULL, level TEXT NOT NULL)')
    phrasal_list = assets / 'phrasal-verbs.tsv'
    if phrasal_list.is_file():
        for i, line in enumerate(phrasal_list.read_text(encoding='utf-8').splitlines(), 1):
            phrase, level = line.split('\t')[:2]
            db.execute('INSERT INTO phrasal_verbs VALUES(?,?,?)', (i, phrase, level))
            rank[phrase] = 20000 + i
    db.executescript('''
        CREATE TABLE dict_words (key TEXT PRIMARY KEY, word TEXT NOT NULL, rank INTEGER NOT NULL, meaning TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE ru_variants (id INTEGER PRIMARY KEY, word TEXT NOT NULL, meaning TEXT NOT NULL, text TEXT NOT NULL,
            tokens INTEGER NOT NULL, rank INTEGER NOT NULL);
        CREATE TABLE ru_search (key TEXT NOT NULL, variant INTEGER NOT NULL, PRIMARY KEY(key, variant)) WITHOUT ROWID;
    ''')
    seen_meaning = set()
    for word, pos, meaning in db.execute("SELECT word,pos,meaning FROM examples WHERE source IN (0,2) AND pos<>'artifact' ORDER BY source,id").fetchall():
        key = norm(word)
        r = rank.get(key, 99999)
        db.execute('INSERT OR IGNORE INTO dict_words VALUES(?,?,?,?)', (key, word, r, meaning))
        if (key, pos, meaning) in seen_meaning:
            continue
        seen_meaning.add((key, pos, meaning))
        for variant in _re.split('[,;]', meaning):
            text = norm(variant)
            if not text:
                continue
            tokens = [t for t in _re.split(r'[^\w-]+', text) if t and not t.isdigit()]
            cur = db.execute('INSERT INTO ru_variants(word,meaning,text,tokens,rank) VALUES(?,?,?,?,?)', (word, meaning, text, len(tokens), r))
            vid = cur.lastrowid
            for token in tokens:
                for k in lemmas.get(token, set()) | {token}:
                    db.execute('INSERT OR IGNORE INTO ru_search VALUES(?,?)', (k, vid))
    db.executescript('''
        CREATE INDEX dict_words_rank ON dict_words(rank);
        CREATE INDEX tense_examples_word ON tense_examples(word COLLATE NOCASE);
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
