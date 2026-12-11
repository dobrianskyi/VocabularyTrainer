# Tense drills

`assets/grammar-drills.tsv` holds the speaking drills: a meaning line in Russian, a Russian sentence to say
in English, the English answer, the tense form and a one-line reason. `assets/grammar-usage.tsv` gives each
tense a short card: what it is for (Зачем?), one model sentence with its translation, and what would be
lost with the nearest other tense (5 tab-separated fields); `assets/grammar-examples.tsv` has 4–6 model sentences per tense.

`assets/grammar-core.tsv` is the **base set**: three key examples per tense (statement, negative, question) in the
same 7-field format, ids `core-<tag>-1…3`. The learner memorises them first (“Base · 3 per tense” in Speaking
drills; it opens on statements only, negatives and questions are added from the sentence-type list), then moves to the full drills. Base answers have their own review schedule but do not change the tense
score, which measures the full drills. Check it with `scripts/check-grammar.py --file assets/grammar-core.tsv`.

The goal of every drill: **the learner sees why this tense is used here and turns the situation into English
quickly.** It trains choosing the tense, not remembering words: short sentences, the simplest words, one
purpose per situation.

## Format of a drill (7 tab-separated fields)

```
id	tense	situation (ru)	sentence (ru)	answer (en)	form	reason (ru)
```

- **id** — `family-tag-n`, lower-case ASCII. `family` is the everyday action from the list below (no hyphen),
  `tag` the tense tag, `n` a number: `bus-pastperf-1`. Drills of one family in different tenses let the learner
  compare tenses on the same action.
- **tense** — exactly one of the names in `grammar-usage.tsv`.
- **situation** — the meaning line shown above the sentence as «Смысл: …»: one short Russian sentence (up to 75
  characters, at most 100) saying what the speaker wants to convey — the point that decides the tense (it happened
  first, it is going on right now, it is a habit, the result matters now, the plan was made earlier). No English, no
  tense names, no words of the answer.
- **sentence** — what to say, in natural Russian, close to the English answer.
- **answer** — the most natural English sentence, **at most 8 words, preferably 4–6**, words from the most frequent ~1,000
  (never rarer than the first 3,000 of `english-frequency.txt`). Contractions as people speak: *I’ve*, *didn’t*.
- **form** — the verb form being trained, as it appears in the answer: `had left`, `am cooking`, `did … go`.
- **reason** — shown after the answer, strictly `Суть: <the point>. А если сказать <the answer in the nearest other
  tense> — «<what it would mean>»: пропадёт «<what is lost>».`, up to 170 characters (at most 220). Example: «Суть: поезд
  ушёл раньше, чем ты пришёл. А если сказать The train left when I came — «ушёл, как я пришёл»: пропадёт «я опоздал».»

## Rules

1. **One purpose per drill.** The situation, sentence and reason all point to the same use of the tense.
2. **Simple words, simple life.** Home, food, work, school, shop, bus, weather, friends, family. No rare words,
   no idioms, no long sentences, no names except Tom and Anna.
3. **The situation decides the tense.** Another tense must sound wrong or mean something else in that
   situation. If two tenses fit equally, rewrite the situation.
4. **Mix of sentence types:** about 60% statements, 20% negatives, 20% questions per tense.
5. **Correct and natural English and Russian.** British or American spelling, but consistent within a drill.
6. **No duplicates:** every answer is unique in the file.

## Families (everyday actions)

eat, cook, sleep, work, read, write, call, walk, run, swim, drive, bus, train, rain, snow, shop, buy, pay,
clean, wash, watch, play, study, learn, wait, open, close, lose, find, meet, leave, arrive, visit, help, start,
finish, drink, sing, live, move, fix, break, send, rest, travel, rent, sell, paint, build, grow; for the
constructions also everyday things such as hair, car, phone, door, doctor, milk, money (the full list is FAMILIES in
`scripts/check-grammar.py`).

## Tense tags

| Tense | tag | Tense | tag |
|---|---|---|---|
| Present simple | `pres` | Future with will | `will` |
| Present continuous | `presc` | Be going to | `goingto` |
| Past simple | `past` | Future arrangement | `arr` |
| Past continuous | `pastc` | Timetable | `tt` |
| Present perfect | `presperf` | Future continuous | `futc` |
| Past perfect | `pastperf` | Future perfect | `futperf` |
| Present perfect continuous | `presperfc` | Future perfect continuous | `futperfc` |
| Past perfect continuous | `pastperfc` | | |

## Constructions

Beside the tenses there are frequent patterns with no direct Russian equivalent. They are topics of their own, listed
after the tenses (in `grammar-usage.tsv` order) and selectable together as **All constructions** (the tenses as
**All tenses**). The format and rules are the same; the reason compares with the nearest other way to say it, or says
that the other form is not English (`А если сказать I enjoy to cook — так не говорят: …`). Negatives contain not,
n’t or never (not “no”), so they are counted as negatives. Four contrast pairs set a construction against the plain
tense said instead: Used to ↔ Past simple, Passive ↔ Past simple, Have something done ↔ Past simple, There is /
there are ↔ Present simple. Grammar stats show the tenses and the constructions as two groups, and the base set.

| Topic | tag | Topic | tag |
|---|---|---|---|
| Passive | `passive` | Used to | `usedto` |
| Gerund or infinitive | `gerinf` | Have something done | `causative` |
| Modal verbs | `modal` | There is / there are | `thereis` |
| Conditionals | `cond` | It is / it takes | `itis` |

## Checking

```
python3 -I scripts/check-grammar.py          # summary; non-zero exit on errors
python3 -I scripts/check-grammar.py --list   # every problem
```
