#!/usr/bin/env python3
"""Build the read-only examples database from the project's TSV sources.

Usage: build-example-db.py OUTPUT [AUTHORED_TSV]
AUTHORED_TSV defaults to assets/authored-frequency-examples.tsv; tests pass a
small fixture so they do not depend on the dictionary being rewritten."""
import csv
import sqlite3
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[1]
out = Path(sys.argv[1])
authored = Path(sys.argv[2]) if len(sys.argv) > 2 else root / 'assets' / 'authored-frequency-examples.tsv'
out.unlink(missing_ok=True)
with sqlite3.connect(out) as db:
    db.executescript('''
        PRAGMA page_size = 4096;
        CREATE TABLE examples (
            id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            meaning TEXT NOT NULL, en TEXT NOT NULL, ru TEXT NOT NULL,
            source INTEGER NOT NULL CHECK(source IN (0,1,2))
        );
        CREATE INDEX examples_word ON examples(word COLLATE NOCASE, source, id);
    ''')
    for path, source, fields in [(authored, 0, 5),
                                  (root / 'assets' / 'lesson-examples.tsv', 1, 4),
                                  (root / 'assets' / 'frequency-glosses.tsv', 2, 5)]:
        name = path.name
        with path.open(encoding='utf-8', newline='') as f:
            for number, row in enumerate(csv.reader(f, delimiter='\t', quoting=csv.QUOTE_NONE), 1):
                if len(row) != fields or any(not x.strip() for x in row):
                    raise ValueError(f'{name}:{number}: expected {fields} nonempty fields')
                if source == 1:
                    word, meaning, en, ru = row
                    pos = ''
                else:
                    word, pos, meaning, en, ru = row
                    if pos == 'artifact':
                        continue
                db.execute('INSERT INTO examples(word,pos,meaning,en,ru,source) VALUES(?,?,?,?,?,?)',
                           (word, pos, meaning, en, ru, source))
    db.execute('ANALYZE')
    if db.execute('PRAGMA integrity_check').fetchone()[0] != 'ok':
        raise RuntimeError('Invalid examples database')
