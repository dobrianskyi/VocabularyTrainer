# Tense drills

`assets/grammar-drills.tsv` holds the speaking drills: a short situation in Russian, a Russian sentence to say
in English, the English answer, the tense form and a one-line reason. `assets/grammar-usage.tsv` gives each
tense a short card: what it is for (Зачем?), one model sentence with its translation, and what would be
lost with the nearest other tense (5 tab-separated fields); `assets/grammar-examples.tsv` has 4–6 model sentences per tense.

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
- **situation** — 1–2 very short Russian sentences (up to 90 characters) that make the purpose of the tense
  visible: the timeline (what happened first), the moment (right now / at eight yesterday), the habit
  (every morning), the result that matters now, the plan already made. It must not contain the answer.
- **sentence** — what to say, in natural Russian, close to the English answer.
- **answer** — the most natural English sentence, **at most 8 words, preferably 4–6**, words from the most frequent ~1,000
  (never rarer than the first 3,000 of `english-frequency.txt`). Contractions as people speak: *I’ve*, *didn’t*.
- **form** — the verb form being trained, as it appears in the answer: `had left`, `am cooking`, `did … go`.
- **reason** — 1–2 short Russian sentences: what this tense emphasises here, and, if useful, what the nearest
  other tense would mean instead. Example: «Сначала ушёл автобус, потом пришёл ты. Had left показывает то, что
  случилось раньше другого прошлого события.»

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
finish, drink, sing, live, move, fix, break, send, rest, travel, rent, sell, paint, build, grow.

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

## Checking

```
python3 -I scripts/check-grammar.py          # summary; non-zero exit on errors
python3 -I scripts/check-grammar.py --list   # every problem
```
