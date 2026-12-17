#!/usr/bin/env python3
"""Check assets/tense-examples.tsv: one example sentence per key tense for a word.

Usage:
    scripts/check-tense-examples.py                 # summary; non-zero exit on errors
    scripts/check-tense-examples.py --list          # every problem with its line
    scripts/check-tense-examples.py --file X.tsv    # check a draft batch

Format, 7 or 8 tab-separated fields:
    word  part of speech  Russian meaning  tense  English sentence  Russian sentence  why  [kind]
kind is statement (the default when the field is absent), negative or question.
The tense is one of TENSES below. The Russian sentence must carry a marker that
lets a Russian speaker pick the tense (уже, только что, собираюсь, завтра…), and
"why" says in one short Russian line why this tense and not the nearest other.
Word, meaning and vocabulary rules are those of check-examples.py.
"""
import argparse
import collections
import csv
import importlib.util
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('check_examples', ROOT / 'scripts' / 'check-examples.py')
ce = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ce)

TENSES = {
    'past': 'Past Simple', 'now': 'Present Continuous', 'perfect': 'Present Perfect',
    'pastcont': 'Past Continuous', 'will': 'Future with will', 'goingto': 'Be going to',
    'arrange': 'Future arrangement', 'pastperf': 'Past Perfect', 'perfcont': 'Present Perfect Continuous',
}
MAX_WORDS = 12
KINDS = {'statement': 'утверждение', 'negative': 'отрицание', 'question': 'вопрос'}


def sentence_kind(en):
    """question if it ends with ?, negative if it has not / n't / never / no one…, else statement."""
    if en.rstrip().endswith('?'):
        return 'question'
    low = ' ' + en.lower().replace('’', "'") + ' '
    if re.search(r"n't\b|\bnot\b|\bnever\b|\bnobody\b|\bno one\b|\bnothing\b|\bnowhere\b", low):
        return 'negative'
    return 'statement'
FUTURE_TIME = r'\b(tomorrow|tonight|next|on (monday|tuesday|wednesday|thursday|friday|saturday|sunday)|this (evening|weekend|afternoon|summer|winter|friday|saturday|sunday|week|month|year)|at (\w+ )?(six|seven|eight|nine|ten|eleven|twelve|one|two|three|four|five|noon|\d+)|in (june|july|august|may|april|march|september|october|november|december|january|february)|soon|later)\b'
MARKERS = {
    'perfect': r'уже|ещё не|еще не|только что|никогда|когда-нибудь|наконец|недавно|ни разу|впервые|до сих пор|с тех пор|опять|снова|за последн|в этом (году|месяце)|сегодня|за всю|не могу|теперь|столько раз',
    'perfcont': r'уже|с утра|с \w+|весь|всё|все утро|целый|давно|последнее время|час|недел|месяц|лет|года',
    'pastperf': r'уже|до того|к тому времени|раньше|ещё не|еще не|прежде|перед тем|до этого|только что',
    'pastcont': r'когда|в тот момент|пока|в \w+ час|весь вечер|всё утро|все утро|в это время|как раз|вчера в',
    'now': r'сейчас|в данный момент|прямо|смотри|слышишь|тише|посмотри|в эту минуту|пока',
    'arrange': r'завтра|сегодня вечером|сегодня в|в понедельник|во вторник|в среду|в четверг|в пятницу|в субботу|в воскресенье|на выходных|на следующей неделе|в \w+ час|в \d+|договорил|вечером|через|в (январе|феврале|марте|апреле|мае|июне|июле|августе|сентябре|октябре|ноябре|декабре)|летом|зимой',
    'goingto': r'собира|вот-вот|сейчас (пойд|упад|сломается|разобьёт|начн|лопн|взорв)|планир|намерен|решил',
}


def expand(text):
    t = ' ' + text.lower().replace('’', "'") + ' '
    for short, full in [("won't", 'will not'), ("can't", 'can not'), ("n't", ' not'), ("'ve", ' have'),
                        ("'ll", ' will'), ("'m", ' am'), ("'re", ' are'), ("'d", ' had'), ("'s", ' is')]:
        t = t.replace(short, full)
    return ' '.join(re.findall(r"[a-z]+", t))


participles = set()
past_forms = set()
for line in (ce.ASSETS / 'verb-forms.tsv').read_text(encoding='utf-8').splitlines():
    cells = line.split('\t')
    if len(cells) >= 3:
        past_forms |= {f.strip() for f in cells[1].split('/') if f.strip()}
        participles |= {f.strip() for f in cells[2].split('/') if f.strip()}
PP = r'(\w+ed|' + '|'.join(sorted(map(re.escape, participles), key=len, reverse=True)) + r')'
SUBJ = r'(\w+ )?'                 # a subject in questions: have you seen, was she cooking
ADV = r'(not |never |already |just |ever |always |still |really |finally |recently |all )*'


def detect(en):
    s = expand(en)
    s_is_has = s.replace(' is been ', ' has been ')
    found = set()
    if re.search(rf'\b(have|has|is)\b {SUBJ}{ADV}been \w+ing\b', s_is_has):
        found.add('perfcont')
    if re.search(rf'\bhad\b {SUBJ}{ADV}{PP}\b', s) and not re.search(r'\bhad (to|a|an|the|some|no|my|your|his|her|our|their|been)\b', s):
        found.add('pastperf')
    if (re.search(rf'\b(have|has)\b {SUBJ}{ADV}{PP}\b', s) or re.search(rf'\bis {ADV}{PP}\b', s) and "'s" in en.replace('’', "'")) \
            and not re.search(r'\b(have|has) (to|a|an|the|some|no|any|my|your|his|her|our|their|got to|one|two|three|lots|many|much|time|fun|dinner|lunch|breakfast)\b', s):
        found.add('perfect')
    if re.search(rf'\b(was|were)\b {SUBJ}{ADV}\w+ing\b', s) and not re.search(r'\b(was|were) going to\b', s):
        found.add('pastcont')
    if re.search(rf'\b(am|is|are)\b {SUBJ}{ADV}going to\b', s):
        found.add('goingto')
    if re.search(r'\bwill\b', s) and not re.search(r'\bwill (not )?(have|be) \w+(ed|ing)\b', s):
        found.add('will')
    cont = re.search(rf'\b(am|is|are)\b {SUBJ}{ADV}(?!going to)\w+ing\b', s)
    if cont:
        found.add('arrange' if re.search(FUTURE_TIME, s) else 'now')
    words = s.split()
    if (re.search(r'\b(did|was|were)\b', s) or any(w in past_forms for w in words) or re.search(r'\b\w+ed\b', s)) \
            and not found & {'perfect', 'pastperf', 'pastcont', 'perfcont'}:
        found.add('past')
    return found


# Meanings of the authored examples: a tense row must share a variant with one,
# so the card of that meaning finds it.
AUTHORED = collections.defaultdict(set)
for line in (ce.ASSETS / 'authored-frequency-examples.tsv').read_text(encoding='utf-8').splitlines():
    cells = line.split('\t')
    if len(cells) == 5:
        AUTHORED[ce.norm(cells[0])] |= {ce.norm(v) for v in re.split('[,;]', cells[2]) if v.strip()}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--list', action='store_true')
    ap.add_argument('--file', type=Path, default=ce.ASSETS / 'tense-examples.tsv')
    args = ap.parse_args()
    problems = []
    report = lambda sev, kind, n, text: problems.append((sev, kind, n, text))
    seen_en, ru_to_en = {}, collections.defaultdict(set)
    per_word = collections.defaultdict(collections.Counter)
    rows = 0
    with args.file.open(encoding='utf-8', newline='') as f:
        for n, row in enumerate(csv.reader(f, delimiter='\t', quoting=csv.QUOTE_NONE), 1):
            if not row or not ''.join(row).strip():
                continue
            rows += 1
            if len(row) not in (7, 8) or any(not c.strip() for c in row):
                report('E', 'нужно 7 или 8 непустых полей', n, '\t'.join(row)[:100])
                continue
            word, pos, meaning, tense, en, ru, why = (c.strip() for c in row[:7])
            kind = row[7].strip() if len(row) == 8 else 'statement'
            if kind not in KINDS:
                report('E', 'тип фразы: statement, negative или question', n, kind)
                continue
            if sentence_kind(en) != kind:
                report('E', f'английская фраза не {KINDS[kind]}', n, en)
            if kind == 'question' and not ru.rstrip().endswith('?'):
                report('E', 'русский вопрос должен кончаться на ?', n, ru)
            if kind == 'negative' and not re.search(r'(^|[^а-яё])(не|нет|никогда|ни)([^а-яё]|$)', ru.lower()):
                report('E', 'в русском отрицании нет «не / нет / никогда»', n, ru)
            key = ce.norm(word)
            if tense not in TENSES:
                report('E', 'неизвестное время', n, tense)
                continue
            per_word[key][(tense, kind)] += 1
            if per_word[key][(tense, kind)] > 1:
                report('E', 'у слова уже есть пример этого времени', n, f'{word} {tense}')
            if key not in ce.ranks:
                report('E', 'слова нет в english-frequency.txt', n, word)
            if pos not in ce.PARTS:
                report('E', 'неизвестная часть речи', n, pos)
            if re.search(r'[^а-яё \-,;]', meaning.lower()):
                report('E', 'в значении только русские слова', n, meaning)
            if not {ce.norm(v) for v in re.split('[,;]', meaning) if v.strip()} & AUTHORED[key]:
                report('E', 'значение не совпадает ни с одним значением слова в словаре', n, f'{word}: {meaning}')
            if en[-1] not in '.!?' or ru[-1] not in '.!?':
                report('E', 'фраза должна заканчиваться . ! или ?', n, f'{en} | {ru}')
            if len(en.split()) > MAX_WORDS:
                report('E', f'английская фраза длиннее {MAX_WORDS} слов', n, en)
            tokens = ce.en_tokens(en)
            present = (key in ce.norm(en)) if ' ' in key else any(ce.en_matches(w, key) for w in tokens)
            if not present:
                report('E', 'изучаемого слова нет в английской фразе', n, f'{word}: {en}')
            state = ce.ru_span(ru, meaning)
            if state == 'missing':
                report('E', 'русского значения нет в русской фразе', n, f'{meaning}: {ru}')
            elif state == 'ambiguous':
                report('E', 'значение встречается в русской фразе в разных местах', n, f'{meaning}: {ru}')
            limit = max(ce.ranks.get(key, ce.BASE_RANK), ce.BASE_RANK)
            for i, w in enumerate(tokens):
                if ' ' not in key and ce.en_matches(w, key):
                    continue
                if w[0].isupper() and w != 'I' and (i > 0 or ce.en_rank(w) is None):
                    continue
                r = ce.en_rank(w)
                if r is not None and r > limit:
                    report('E', 'слово во фразе реже допустимого', n, f'{w} (ранг {r} > {limit}): {en}')
            found = detect(en)
            if tense not in found:
                report('E', f'фраза не в заявленном времени ({TENSES[tense]})', n, f'{en} → {sorted(found) or "?"}')
            marker = MARKERS.get(tense)
            if marker and not re.search(marker, ru.lower().replace('ё', 'е') + ' ' + ru.lower()):
                report('E', 'в русской фразе нет подсказки времени', n, f'{TENSES[tense]}: {ru}')
            if not re.search('[а-яё]', why.lower()) or len(why) > 140:
                report('E', 'пояснение: одна русская строка до 140 символов', n, why)
            first = seen_en.setdefault((key, en), n)
            if first != n:
                report('E', 'английская фраза повторяется у того же слова', n, en)
            ru_to_en[ce.norm(ru)].add((key, en))
    for ru, pairs in ru_to_en.items():
        if len({e for _, e in pairs}) > 1 and len({k for k, _ in pairs}) > 1:
            report('E', 'одна русская фраза — разные английские фразы', 0, f'{ru} → ' + ' | '.join(sorted(e for _, e in pairs)))
    kinds = collections.Counter((s, k) for s, k, _, _ in problems)
    print(f'Строк: {rows}; слов: {len(per_word)}')
    for (sev, kind), c in sorted(kinds.items(), key=lambda x: (x[0][0] != 'E', -x[1])):
        print(f'  {"ОШИБКА" if sev == "E" else "внимание"}: {kind} — {c}')
    if args.list:
        for sev, kind, n, text in sorted(problems, key=lambda p: p[2]):
            print(f'{n or "-"}\t{sev}\t{kind}\t{text}')
    return 1 if any(p[0] == 'E' for p in problems) else 0


if __name__ == '__main__':
    sys.exit(main())