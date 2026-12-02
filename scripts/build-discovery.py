"""Build the offline discovery catalogue from the bundled, attributed sentence pairs."""
import gzip
import re
import sqlite3
from collections import Counter, defaultdict
from pathlib import Path

assets = Path(__file__).resolve().parents[1] / "assets"
ranks = {w: i for i, w in enumerate((assets / "english-frequency.txt").read_text().splitlines(), 1)}
normalize = lambda s: s.lower().replace("ё", "е").replace("\u0301", "")
with gzip.open(assets / "ru-lemmas.tsv.gz", "rt") as f:
    lemmas = dict(normalize(line.rstrip()).split("\t") for line in f)
with gzip.open(assets / "pronunciation.tsv.gz", "rt") as f:
    pronounced = {line.split("\t")[0] for line in f}
senses = defaultdict(dict)
forms = {}
with gzip.open(assets / "senses.tsv.gz", "rt") as f:
    for line in f:
        word, part, meaning, _, ipa = line.rstrip("\n").split("\t")
        if part == "=":
            forms[word] = meaning
        if word not in ranks or ranks[word] > 5000 or not (ipa or word in pronounced):
            continue
        if part not in {"verb", "noun", "adjective", "adverb"}:
            continue
        for gloss in re.split("[,;]", normalize(meaning)):
            gloss = gloss.strip()
            if re.fullmatch("[а-я]{3,}", gloss):
                senses[word].setdefault(gloss, part)
english = re.compile("[A-Za-z]+(?:['’][A-Za-z]+)?")
russian = re.compile("[а-я]+")
# Function words and auxiliaries have incidental dictionary senses that make poor targets.
for word in "it that on do no all so as up off doing should must can will have be one two any out about after before over away don".split():
    senses.pop(word, None)
best = defaultdict(dict)
english_count, russian_count, paired = Counter(), Counter(), Counter()

with sqlite3.connect((assets / "examples.sqlite3").as_uri() + "?mode=ro", uri=True) as db:
    for en, ru in db.execute("SELECT en,ru FROM examples"):
        en_words = set(english.findall(en.lower()))
        ru_words = {lemmas.get(w, w) for w in russian.findall(normalize(ru))}
        english_count.update(en_words)
        russian_count.update(ru_words)
        for w in en_words.intersection(senses):
            paired.update((w, g) for g in ru_words.intersection(senses[w]))
    total, = db.execute("SELECT count(*) FROM examples").fetchone()
    for en, ru, credit in db.execute("SELECT en,ru,credit FROM examples"):
        tokens = english.findall(en)
        if not 3 <= len(tokens) <= 8 or not 2 <= len(ru.split()) <= 10:
            continue
        if not re.fullmatch(r"[A-Za-z ’',.?!]+", en) or not re.fullmatch(r"[А-Яа-яЁё ,.!?—-]+", ru):
            continue
        if any(t.istitle() and t != "I" for t in tokens[1:]):
            continue
        words = [t.lower().replace("’", "'") for t in tokens]
        support = [ranks.get(w, ranks.get(forms.get(w), 99999)) for w in words]
        ru_words = [lemmas.get(w, w) for w in russian.findall(normalize(ru))]
        for i, word in enumerate(words):
            if word not in senses or words.count(word) != 1 or forms.get(word, word) != word:
                continue
            other = support[:i] + support[i+1:]
            if max(other) > 1000:
                continue
            matches = [g for g in senses[word] if ru_words.count(g) == 1]
            if len(matches) != 1:
                continue
            gloss, = matches
            count = paired[word, gloss]
            if count < 2 or count * total < 5 * english_count[word] * russian_count[gloss]:
                continue
            if any(gloss in senses.get(forms.get(w, w), {}) for w in words if w != word):
                continue
            score = (abs(len(words)-4), max(other), sum(other), len(ru), en, ru)
            options = best[word]
            if en not in options or score < options[en][0]:
                options[en] = (score, (word, senses[word][gloss], gloss, en, ru, credit))
            if len(options) > 3:
                del options[max(options, key=lambda k: options[k][0])]
with (assets / "discovery.tsv").open("w") as output:
    for word in sorted(best, key=ranks.get):
        ordered = sorted(best[word].values())
        # Keep a single sense per headword so offline additions on two devices
        # use the same library key even when different examples are eligible.
        sense = ordered[0][1][1:3]
        for _, fields in ordered:
            if fields[1:3] == sense:
                print(*fields, sep="\t", file=output)
