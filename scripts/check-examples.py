#!/usr/bin/env python3
"""Check assets/authored-frequency-examples.tsv against the authoring rules.

Usage:
    scripts/check-examples.py                 # summary
    scripts/check-examples.py --list          # every problem with its line number
    scripts/check-examples.py --from 1200     # only lines from 1200 on (one batch)
    scripts/check-examples.py --coverage      # frequency words still without examples

Errors make the exit status non-zero. Warnings are worth a look but may be fine.
The Russian check mirrors the app's highlighting (src/lexicon.rs `span`): every
form of the Russian meaning is reduced to its lemma, so «знаю» matches «знать».
"""
import argparse
import collections
import csv
import gzip
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / 'assets'
FILE = ASSETS / 'authored-frequency-examples.tsv'
# Other words may always come from levels A1–B1 (frequency-levels.tsv).
BASE_RANK = sum(1 for line in (ASSETS / 'frequency-levels.tsv').read_text(encoding='utf-8').splitlines()
                if line.split('\t')[1] in ('a1', 'a2', 'b1'))
MAX_WORDS = 10        # hard limit for the English sentence
PARTS = {'noun', 'verb', 'adjective', 'adverb', 'preposition', 'conjunction',
         'pronoun', 'determiner', 'interjection', 'numeral', 'modal verb', 'phrasal verb'}

ranks = {}
for i, line in enumerate((ASSETS / 'english-frequency.txt').read_text(encoding='utf-8').splitlines(), 1):
    ranks.setdefault(line.strip().lower(), i)
aliases = dict(l.split('\t')[:2] for l in (ASSETS / 'frequency-verb-aliases.tsv').read_text(encoding='utf-8').splitlines() if '\t' in l)
verb_forms = collections.defaultdict(set)
for line in (ASSETS / 'verb-forms.tsv').read_text(encoding='utf-8').splitlines():
    cells = line.split('\t')
    for cell in cells[1:5]:
        for form in cell.split('/'):
            if form.strip():
                verb_forms[form.strip().lower()].add(cells[0].lower())
glossed = {l.split('\t')[0].lower() for l in (ASSETS / 'frequency-glosses.tsv').read_text(encoding='utf-8').splitlines()}
ru_lemmas = collections.defaultdict(set)   # a form may have several lemmas («моя»: мой, мыть)
for line in gzip.decompress((ASSETS / 'ru-lemmas.tsv.gz').read_bytes()).decode('utf-8').splitlines():
    form, _, lemma = line.partition('\t')
    ru_lemmas[form].add(lemma)

SUFFIXES = [('ies', 'y'), ('ied', 'y'), ('ier', 'y'), ('iest', 'y'), ('es', ''), ('s', ''), ('ed', ''), ('ed', 'e'),
            ('ing', ''), ('ing', 'e'), ('er', ''), ('er', 'e'), ('est', ''), ('est', 'e'), ("'s", ''), ("s'", 's')]
CONTRACTIONS = {"ca": "can", "wo": "will", "sha": "shall", "ai": "be"}


def norm(s):
    return ' '.join(s.lower().replace('ё', 'е').replace('’', "'").replace('́', '').split())


def en_candidates(token):
    t = norm(token)
    yield t
    if t.endswith("n't"):
        t = t[:-3]
        t = CONTRACTIONS.get(t, t)
        yield t
    elif "'" in t and t not in ranks:
        t = t.split("'")[0]
        yield t
    if t in aliases:
        yield aliases[t]
    yield from verb_forms.get(t, ())
    for end, rep in SUFFIXES:
        if t.endswith(end) and len(t) > len(end) + 1:
            base = t[:-len(end)] + rep
            yield base
            if end in ('ed', 'ing', 'er', 'est') and len(base) > 2 and base[-1] == base[-2]:
                yield base[:-1]      # stopped -> stop, bigger -> big


def en_rank(token):
    found = [ranks[c] for c in en_candidates(token) if c in ranks]
    return min(found) if found else None


def en_matches(token, head):
    return head in set(en_candidates(token))


def phrase_present(sentence, phrase):
    """A multiword head (give up, look forward to) with its verb in any form: gave up, is looking forward to."""
    words = phrase.split()
    tokens = [norm(t) for t in en_tokens(sentence)]
    for i in range(len(tokens) - len(words) + 1):
        if en_matches(tokens[i], words[0]) and tokens[i + 1:i + len(words)] == words[1:]:
            return True
    return False


# Phrasal verbs (assets/phrasal-verbs.tsv) are headwords of their own file.
PHRASAL = {}
if (ASSETS / 'phrasal-verbs.tsv').is_file():
    for line in (ASSETS / 'phrasal-verbs.tsv').read_text(encoding='utf-8').splitlines():
        cells = line.split('\t')
        if len(cells) >= 2:
            PHRASAL[cells[0]] = cells[1]


def en_tokens(sentence):
    return re.findall(r"[A-Za-z][A-Za-z'’-]*", sentence)


def ru_tokens(sentence):
    out = []
    for m in re.finditer(r"[^\W\d_][\w'’́-]*", sentence):
        out.append((m.start(), m.end(), norm(m.group())))
    return out


try:  # Optional: full OpenCorpora analysis for words not yet in ru-lemmas.tsv.gz
    import pymorphy3
    _morph = pymorphy3.MorphAnalyzer()

    def morph_lemmas(word):
        return {p.normal_form.replace('ё', 'е') for p in _morph.parse(word)}
except ImportError:
    def morph_lemmas(word):
        return set()


def ru_same(token, goal):
    if token == goal:
        return True
    if (ru_lemmas.get(token, set()) | {token}) & (ru_lemmas.get(goal, set()) | {goal}):
        return True
    # New meanings enter the table only after the next build-ru-lemmas.py run.
    if (morph_lemmas(token) | {token}) & (morph_lemmas(goal) | {goal}):
        return True
    # Short adjectives («совместимы», «готов»), same rule as src/lexicon.rs.
    for end in ('ый', 'ий', 'ой'):
        stem = goal[:-2]
        # Short forms; -нн- of the full form becomes -н- (уверенный → уверен).
        for short in {stem, stem[:-1] if stem.endswith('нн') else stem}:
            if goal.endswith(end) and len(short) > 2 and token.startswith(short) and token[len(short):] in ('', 'а', 'о', 'ы', 'и'):
                return True
    return False


def ru_span(sentence, meaning):
    """Return 'ok', 'missing' or 'ambiguous' exactly like the app's highlighter."""
    tokens = ru_tokens(sentence)
    hits = []
    for gloss in re.split('[,;]', meaning):
        parts = norm(gloss).split()
        if not parts:
            continue
        for i in range(len(tokens) - len(parts) + 1):
            chunk = tokens[i:i + len(parts)]
            if all(sentence[a[1]:b[0]].isspace() for a, b in zip(chunk, chunk[1:])) \
                    and all(ru_same(t[2], g) for t, g in zip(chunk, parts)):
                hits.append((chunk[0][0], chunk[-1][1]))
    if not hits:
        return 'missing'
    return 'ok' if all(h == hits[0] for h in hits) else 'ambiguous'


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--list', action='store_true', help='print every problem')
    ap.add_argument('--from', dest='start', type=int, default=1, help='first line to check')
    ap.add_argument('--coverage', action='store_true', help='list frequency words without examples')
    ap.add_argument('--file', type=Path, default=FILE)
    args = ap.parse_args()

    problems = []          # (severity, kind, line, text)
    def report(sev, kind, line, text):
        problems.append((sev, kind, line, text))

    rows = []
    with args.file.open(encoding='utf-8', newline='') as f:
        for n, row in enumerate(csv.reader(f, delimiter='\t', quoting=csv.QUOTE_NONE), 1):
            if len(row) != 5 or any(not c.strip() for c in row):
                report('error', 'format: нужно 5 непустых полей', n, '\t'.join(row))
                continue
            if any(c != c.strip() for c in row):
                report('error', 'format: пробелы по краям поля', n, '\t'.join(row))
            rows.append((n, *[c.strip() for c in row]))

    seen_rows, en_seen = set(), {}
    ru_heads = collections.defaultdict(set)
    ru_english = collections.defaultdict(set)
    meaning_heads = collections.defaultdict(set)
    per_sense = collections.Counter()
    for n, head, pos, meaning, en, ru in rows:
        key = norm(head)
        ru_heads[norm(ru)].add(key)
        ru_english[norm(ru)].add((key, en))
        meaning_heads[(pos, norm(meaning))].add(key)
        per_sense[(key, pos, norm(meaning))] += 1
        dup = (key, pos, norm(meaning), en, ru)
        first_en = en_seen.setdefault((key, en), n)
        if n < args.start:
            seen_rows.add(dup)
            continue
        if dup in seen_rows:
            report('error', 'точный дубль строки', n, en)
        seen_rows.add(dup)
        if first_en != n:
            report('error', 'английская фраза повторяется у того же слова', n, f'{en} (первая в строке {first_en})')
        if key not in ranks and key not in PHRASAL:
            report('error', 'слова нет в english-frequency.txt', n, head)
        if pos not in PARTS:
            report('error', 'неизвестная часть речи', n, pos)
        if re.search(r"[^а-яё \-,;]", meaning.lower()):
            report('error', 'в значении только русские слова (без скобок, латиницы, пояснений)', n, meaning)
        if en[-1] not in '.!?' or ru[-1] not in '.!?':
            report('error', 'фраза должна заканчиваться . ! или ?', n, f'{en} | {ru}')
        words = en_tokens(en)
        if len(en.split()) > MAX_WORDS:
            report('error', f'английская фраза длиннее {MAX_WORDS} слов', n, en)
        if ' ' in key:
            present = key in norm(en) or phrase_present(en, key)
        else:
            present = any(en_matches(w, key) for w in words)
        if not present:
            report('error', 'изучаемого слова нет в английской фразе', n, f'{head}: {en}')
        state = ru_span(ru, meaning)
        if state == 'missing':
            report('error', 'русского значения нет в русской фразе (подсветка не сработает)', n, f'{meaning}: {ru}')
        elif state == 'ambiguous':
            report('error', 'значение встречается в русской фразе в разных местах', n, f'{meaning}: {ru}')
        limit = max(ranks.get(key, BASE_RANK), BASE_RANK)
        for i, w in enumerate(words):
            if ' ' not in key and en_matches(w, key):
                continue
            if ' ' in key and any(en_matches(w, part) for part in key.split()):
                continue          # the words of a phrasal verb itself (doze off)
            if w[0].isupper() and w != 'I':
                if i > 0 or en_rank(w) is None:
                    continue          # a name; not counted as vocabulary
            r = en_rank(w)
            if r is None:
                report('warning', 'слово вне частотного списка', n, f'{w}: {en}')
            elif r > limit:
                report('error', 'слово во фразе реже допустимого', n, f'{w} (ранг {r} > {limit}): {en}')

    for ru, pairs in ru_english.items():
        # The same pair may illustrate two words of one sentence (me/truth).
        # Ambiguous only when one Russian sentence leads to different English.
        if len({en for _, en in pairs}) > 1 and len({k for k, _ in pairs}) > 1:
            report('error', 'одна русская фраза — разные английские фразы', 0,
                   f'{ru} → ' + ' | '.join(sorted(f'{k}: {en}' for k, en in pairs)))
        elif len({k for k, _ in pairs}) > 1:
            report('warning', 'одна пара у нескольких слов (допустимо, но меньше разнообразия)', 0,
                   f'{ru} → {", ".join(sorted({k for k, _ in pairs}))}')
    for (pos, meaning), heads in meaning_heads.items():
        if len(heads) > 1:
            report('warning', 'одинаковое русское значение у разных слов (нужно различать)', 0,
                   f'{pos} «{meaning}» → {", ".join(sorted(heads))}')
    for (head, pos, meaning), count in per_sense.items():
        if count < 2:
            report('warning', 'у значения меньше 2 примеров', 0, f'{head} {pos} «{meaning}»')

    covered = {norm(r[1]) for r in rows}
    missing = [w for w, _ in sorted(ranks.items(), key=lambda x: x[1]) if w not in covered and w not in glossed]

    kinds = collections.Counter((sev, kind) for sev, kind, _, _ in problems)
    checked = sum(1 for r in rows if r[0] >= args.start)
    print(f'Строк проверено: {checked} (всего в файле {len(rows)}); слов с примерами: {len(covered & set(ranks))} из {len(ranks)}; '
          f'без примеров (кроме служебных из frequency-glosses.tsv): {len(missing)}')
    for (sev, kind), count in sorted(kinds.items(), key=lambda x: (x[0][0] != 'error', -x[1])):
        print(f'  {"ОШИБКА" if sev == "error" else "внимание"}: {kind} — {count}')
    if args.list:
        for sev, kind, n, text in sorted(problems, key=lambda p: (p[2], p[1])):
            print(f'{n or "-"}\t{"E" if sev == "error" else "W"}\t{kind}\t{text}')
    if args.coverage:
        print('Без примеров (по частоте):', ' '.join(missing))
    return 1 if any(p[0] == 'error' for p in problems) else 0


if __name__ == '__main__':
    sys.exit(main())
