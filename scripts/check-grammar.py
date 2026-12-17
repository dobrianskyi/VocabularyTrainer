#!/usr/bin/env python3
"""Check assets/grammar-drills.tsv against docs/grammar.md.

Usage:
    scripts/check-grammar.py               # summary; non-zero exit on errors
    scripts/check-grammar.py --list        # every problem with its line number
    scripts/check-grammar.py --file X.tsv  # check a draft file instead
    scripts/check-grammar.py --file assets/grammar-core.tsv  # the base set (3 per tense)
"""
import argparse
import collections
import importlib.util
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('check_examples', ROOT / 'scripts' / 'check-examples.py')
words = importlib.util.module_from_spec(spec)
spec.loader.exec_module(words)          # reuse the frequency ranks and form rules

TAGS = {
    'Present simple': 'pres', 'Present continuous': 'presc', 'Past simple': 'past',
    'Past continuous': 'pastc', 'Present perfect': 'presperf', 'Past perfect': 'pastperf',
    'Present perfect continuous': 'presperfc', 'Past perfect continuous': 'pastperfc',
    'Future with will': 'will', 'Be going to': 'goingto', 'Future arrangement': 'arr',
    'Timetable': 'tt', 'Future continuous': 'futc', 'Future perfect': 'futperf',
    'Future perfect continuous': 'futperfc',
    # Constructions used beside the tenses.
    'Passive': 'passive', 'Gerund or infinitive': 'gerinf', 'Modal verbs': 'modal',
    'Conditionals': 'cond', 'Used to': 'usedto', 'Have something done': 'causative',
    'There is / there are': 'thereis', 'It is / it takes': 'itis',
}
FAMILIES = set('''eat cook sleep work read write call walk run swim drive bus train rain snow shop buy pay
clean wash watch play study learn wait open close lose find meet leave arrive visit help start finish drink
sing live move fix break send rest travel rent sell paint build grow core
make cut steal speak smoke tell ask see forget remember try stop like want enjoy need use know
bring take give win hair car phone house letter door window doctor
cat milk bank room weather far late cold hot food money'''.split())
NAMES = {'Tom', 'Anna', 'I'}
MAX_WORDS, HARD_RANK, SOFT_RANK = 8, 2000, 1000


def expand(answer):
    """Lower-case tokens with contractions spelled out (I’ve -> i have)."""
    text = answer.lower().replace('’', "'")
    for short, full in [("won't", 'will not'), ("can't", 'can not'), ("n't", ' not'), ("'ve", ' have'),
                        ("'ll", ' will'), ("'m", ' am'), ("'re", ' are'), ("'d", ' had would'), ("'s", ' is has')]:
        text = text.replace(short, full)
    return re.findall(r"[a-z]+", text)


def kind(answer):
    if answer.rstrip().endswith('?'):
        return 'question'
    toks = answer.lower().replace('’', "'").split()
    return 'negative' if any(t in ('not', 'never') or "n't" in t for t in toks) else 'statement'


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--list', action='store_true')
    ap.add_argument('--file', type=Path, default=ROOT / 'assets' / 'grammar-drills.tsv')
    args = ap.parse_args()
    usage = {l.split('\t')[0] for l in (ROOT / 'assets' / 'grammar-usage.tsv').read_text(encoding='utf-8').splitlines() if l}
    problems = []
    report = lambda sev, what, n, text: problems.append((sev, what, n, text))
    ids, answers = {}, {}
    per_tense = collections.defaultdict(collections.Counter)
    soft = 0
    for n, line in enumerate(args.file.read_text(encoding='utf-8').splitlines(), 1):
        if not line.strip():
            continue
        f = line.split('\t')
        if len(f) != 7 or any(not x.strip() for x in f):
            report('E', 'нужно 7 непустых полей', n, line[:80])
            continue
        id_, tense, scene, ru, en, form, reason = f
        if id_ in ids:
            report('E', f'id повторяется (строка {ids[id_]})', n, id_)
        ids.setdefault(id_, n)
        m = re.fullmatch(r'([a-z]+)-([a-z]+)-(\d+)', id_)
        if not m:
            report('E', 'id должен быть family-tag-n', n, id_)
        else:
            if m.group(1) not in FAMILIES:
                report('E', 'семейство не из списка docs/grammar.md', n, id_)
            if TAGS.get(tense) != m.group(2):
                report('E', f'тег не соответствует времени (ожидается {TAGS.get(tense)})', n, id_)
        if tense not in TAGS or tense not in usage:
            report('E', 'неизвестное время', n, tense)
        if en in answers:
            report('E', f'ответ повторяется (строка {answers[en]})', n, en)
        answers.setdefault(en, n)
        if len(en.split()) > MAX_WORDS:
            report('E', f'ответ длиннее {MAX_WORDS} слов', n, en)
        if en[-1] not in '.!?' or ru[-1] not in '.!?':
            report('E', 'фраза должна кончаться на . ! ?', n, f'{en} | {ru}')
        for i, w in enumerate(words.en_tokens(en)):
            if w in NAMES or (w[0].isupper() and i > 0):
                continue
            r = words.en_rank(w)
            if r is None or r > HARD_RANK:
                report('E', f'слово реже первых {HARD_RANK}', n, f'{w}: {en}')
            elif r > SOFT_RANK:
                soft += 1
                report('W', f'слово реже первых {SOFT_RANK} (лучше проще)', n, f'{w}: {en}')
        tokens = set(expand(en))
        missing = [t for t in expand(form) if t not in tokens]   # won't be cooking -> will not be cooking
        if missing:
            report('E', 'форма не совпадает с ответом', n, f'{form} | {en}')
        if len(scene) > 100:
            report('E', 'строка смысла длиннее 100 символов', n, scene)
        elif len(scene) > 75:
            report('W', 'строка смысла длинновата (больше 75 символов)', n, scene)
        if len(en.split()) > 6:
            report('W', 'ответ длиннее 6 слов (лучше короче)', n, en)
        # The line above the phrase: the point to convey, never the tense itself.
        if re.search(r'[A-Za-z]', scene):
            report('E', 'в строке смысла нет английского и названий времён', n, scene)
        if not reason.startswith('Суть:') or 'А если' not in reason:
            report('E', 'объяснение: «Суть: … А если сказать … — …»', n, reason)
        if len(reason) > 220:
            report('E', 'объяснение длиннее 220 символов', n, reason)
        elif len(reason) > 170:
            report('W', 'объяснение длинновато (больше 170 символов)', n, reason)
        if en.lower().rstrip('.!?') in scene.lower():
            report('E', 'ситуация содержит ответ', n, scene)
        per_tense[tense][kind(en)] += 1
    kinds = collections.Counter((s, w) for s, w, _, _ in problems)
    print(f'Упражнений: {len(ids)}; времён: {len(per_tense)}')
    for tense in TAGS:
        c = per_tense.get(tense, collections.Counter())
        total = sum(c.values())
        if total:
            print(f'  {tense:28} {total:4}  утв. {c["statement"]:3}  отр. {c["negative"]:3}  вопр. {c["question"]:3}')
    for (sev, what), count in sorted(kinds.items(), key=lambda x: (x[0][0] != 'E', -x[1])):
        print(f'  {"ОШИБКА" if sev == "E" else "внимание"}: {what} — {count}')
    if args.list:
        for sev, what, n, text in sorted(problems, key=lambda p: p[2]):
            print(f'{n}\t{sev}\t{what}\t{text}')
    return 1 if any(p[0] == 'E' for p in problems) else 0


if __name__ == '__main__':
    sys.exit(main())
