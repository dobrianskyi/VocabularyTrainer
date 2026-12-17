"""Build the learning list from a pinned FrequencyWords en_full.txt download.

Usage: python scripts/build-frequency.py /path/to/en_full.txt
Inflections are grouped only when their analysis is unambiguous. Standalone
words that are also verbs (e.g. saw) remain independent; their counts cannot be
assigned to either sense without context. Other spellings and parts of speech
remain independent.
"""
from collections import Counter, defaultdict
from pathlib import Path
import gzip
import re
import sys

assets = Path(__file__).resolve().parents[1] / 'assets'
parts = defaultdict(set)
explicit_forms = {}
with gzip.open(assets / 'senses.tsv.gz', 'rt') as stream:
    for line in stream:
        fields = line.rstrip('\n').split('\t')
        if len(fields) >= 3:
            if fields[1] == '=':
                explicit_forms[fields[0]] = fields[2]
            else:
                parts[fields[0]].add(fields[1])
# Everyday spoken words explained in frequency-glosses.tsv that the bilingual
# dictionary lacks. Other glossed tokens are forms, fillers or fragments.
GLOSS_HEADWORDS = set("""okay alright gonna wanna gotta kinda dunno mr mom mommy mama papa pal sweetie doc
anymore goodnight cellphone someplace tech undercover destiny heck""".split())
for line in (assets / 'frequency-glosses.tsv').read_text().splitlines():
    cells = line.split('\t')
    if len(cells) > 1 and cells[0] in GLOSS_HEADWORDS:
        parts[cells[0]].add(cells[1])
verbs = {word for word, tags in parts.items() if 'verb' in tags}
aliases = defaultdict(set)
invalid_forms = {'lefted', 'lefting', 'lefts'}
for form, base in explicit_forms.items():
    if base in parts and re.fullmatch('[a-z]+', form):
        aliases[form].add(base)
for line in (assets / 'verb-forms.tsv').read_text().splitlines():
    fields = line.split('\t')
    if len(fields) >= 5:
        for cell in fields[1:5]:
            for form in cell.split(' / '):
                if form != fields[0] and re.fullmatch('[a-z]+', form):
                    aliases[form].add(fields[0])
# Regular forms are generated from dictionary headwords, never from guesses
# about an unknown token. Conflicting candidates stay separate.
for verb in verbs:
    if not re.fullmatch('[a-z]+', verb) or len(verb) < 3:
        continue
    if verb.endswith('y') and verb[-2] not in 'aeiou':
        forms = [verb[:-1]+'ies', verb[:-1]+'ied', verb+'ing']
    else:
        forms = [verb + ('es' if verb.endswith(('s','sh','ch','x','z','o')) else 's'),
                 verb + ('d' if verb.endswith('e') else 'ed'),
                 (verb[:-1] if verb.endswith('e') and not verb.endswith(('ee','ye','oe')) else verb)+'ing']
    for form in forms:
        aliases[form].add(verb)

artifacts = {line.split('\t')[0] for line in (assets / 'frequency-glosses.tsv').read_text().splitlines() if line.split('\t')[1:2] == ['artifact']}
fold_even_with_noun = {'working', 'running', 'going', 'doing', 'getting', 'playing', 'talking', 'walking', 'looking'}
standalone = {'born', 'boring', 'interesting', 'tired', 'excited', 'married', 'worried', 'surprised', 'pleased', 'afraid', 'used', 'learned'}
artifacts.update({'don', 'didn', 'doesn', 'isn', 'wasn', 'weren', 'won', 'wouldn', 'couldn', 'shouldn', 'haven', 'hasn', 'hadn', 'aren', 'mustn'})
# Learner-list curation (2026-12-09). DROP: tokenisation fragments, sound
# interjections, profanity and slurs; personal names, places and brands
# (2026-12-11), which have no learner examples. FOLD: forms whose only meaning is that of
# a list headword (plurals, verb forms, plain gerunds); their counts go to it.
DROP = set("""
em ha o ya eh y la er yo m e ho ed re n f el j st x ye li u k mi en lo si ew yu ty th yi ou ol
dc fa q op ar pi mu bi mp ac xi bc ab nu dr ai uh ah
huh hmm aah yep shh ugh aye nah erm yup yay geez gotcha argh aha whew ciao duh psst mwah wah
phew bah attaboy yikes haha ahoy eureka salaam shalom cheerio lol whoa
fuck fucking fucker motherfucker bitch ass bastard piss crap goddamn asshole bullshit dick whore
pussy slut dammit cunt douche douchebag twat wanker shite shithead cocksucker
nigger retard gypsy negro faggot fag homo poof midget jap chink chinaman eskimo
john jesus joe tom ben henry nick bob jimmy lee martin san alan rick leo ken
josh hank karen jones joey carol stan sally charlotte mason holly oscar miller ian cooper batman
cole maya julian lincoln caesar ford superman bonnie dana khan chan dale perry melissa turner mick
veronica wang finn kay manhattan daphne palmer willy belle mercedes napoleon google apollo holland mack xiao
chandler jun twitter abigail beck freeman yuri merlin fritz shiva oppa goa ethel butch yale ferrari
timothy manchester amazon tong vatican wright mara che taliban sawyer hyung madeleine columbus alabama skinner fleming
cartwright chinatown bentley thatcher klingon wen dixie nashville tung sabine angelica tesla mari sora picard bigfoot
lassie pascal chevy houdini reuben smurf dorian gaga yao ness weber heller fink alba cisco skype
underwood medusa sami medina shanti hui shea sha porsche playboy nbc ipod iphone thunderbird terminator jedi
bleep scoff squeal chirp creak blare thud sniffle squeak muffle crackle snarl inaudible suspenseful clink squawk
clank neigh whimper whinny stammering
milady milord ladyship fatso offscreen thunderclap stakeout scram retch schmuck gringo bleating blabber crummy
runt lowlife wuss schnapps pika nightgown baloney birthmark laddie gigolo synchro goner nightcap intubate
famished wacko seasick datum
""".split())
# Captions for the hard of hearing tag sounds ([grunts], [gasps], [applause]), which
# lifts these words far above their use in general English. Their counts are divided
# so that each lands near the geometric mean of its subtitle rank and its rank in
# general English (wordfreq 3, all forms summed; computed 2026-12-17). Pure sound
# words that are rare in general English are in DROP instead (2026-12-17).
CAPTION_DIVISOR = {w: float(d) for w, d in (pair.split('>') for pair in """
chuckle>6 grunt>6.9 gasp>4.6 groan>5.6 beep>5 narrator>3.6 applause>3.5 chatter>4.5 growl>3.9 sob>2.8
pant>4 screech>3.8 exhale>4 announcer>3.2 giggle>2.4 moan>2.4 gunshot>3.3 honk>3.7 sniff>2.4 ding>2.5
siren>3.2 wail>3.3 rumble>2.6 doorbell>4.2 murmur>2.8 hiss>2.7
""".split())}
# Common nouns that are also frequent character names in films (Jack, Frank,
# Robin): most subtitle occurrences are the name, so the count is cut (2026-12-17).
NAME_DIVISOR = {w: 10 for w in "jack frank smith roger dean jersey robin jay chuck potter heather delta teddy".split()}
FOLD = dict(pair.split('>') for pair in """
days>day minutes>minute words>word heads>head balls>ball points>point hearts>heart brains>brain
bars>bar diamonds>diamond dishes>dish clubs>club funds>fund tails>tail curtains>curtain
peanuts>peanut boards>board bowls>bowl crabs>crab beads>bead darts>dart threads>thread
scraps>scrap metals>metal rushes>rush tens>ten fours>four fives>five shits>shit teens>teen
approaches>approach assets>asset lyrics>lyric sniffles>sniffle chills>chill cramps>cramp
splits>split studies>study comics>comic falls>fall chaps>chap terms>term
making>make finding>find flying>fly dancing>dance spending>spend connected>connect
included>include located>locate reporting>report intended>intend associated>associate
voting>vote focusing>focus coloring>color
eating>eat drinking>drink singing>sing listening>listen waiting>wait thinking>think
seeing>see speaking>speak coming>come fighting>fight driving>drive sleeping>sleep
holding>hold hanging>hang shouting>shout breathing>breathe planning>plan bleeding>bleed
beating>beat cleaning>clean closing>close studying>study barking>bark approaching>approach
learning>learn dating>date reading>read killing>kill guys>guy
""".split())
counts = Counter()
with open(sys.argv[1], encoding='utf-8') as stream:
    for line in stream:
        word, count = line.rsplit(' ', 1)
        if not re.fullmatch('[a-z]+', word) or word in artifacts:
            continue
        candidates = aliases.get(word, set())
        # An exact dictionary form is evidence even when it has no standalone
        # dictionary entry. Preserve independent verbs such as saw and found.
        can_fold = (len(candidates) == 1 and word not in verbs and word not in standalone
                    and (word in explicit_forms or word in fold_even_with_noun or 'noun' not in parts.get(word, set())))
        if can_fold:
            word = next(iter(candidates))
        word = FOLD.get(word, word)
        if word not in parts or not (parts[word] - {'proper noun', 'abbreviation', 'symbol'}):
            continue
        counts[word] += int(count)
# Keep the prior 10,000 headwords and introduce vetted supplemental
# headwords without charging their raw occurrences to a different lemma.
base = (assets / 'frequency-original-headwords.txt').read_text().splitlines()
additions = {}
for line in (assets / 'frequency-additions.tsv').read_text().splitlines():
    word, count = line.split('\t')
    additions[word] = int(count)
for word, count in additions.items():
    if word in DROP or word in FOLD:
        continue          # FOLD counts already went to the headword above
    candidates = aliases.get(word, set())
    can_fold = (len(candidates) == 1 and word not in verbs and word not in standalone
                and (word in explicit_forms or word in fold_even_with_noun or 'noun' not in parts.get(word, set())))
    if can_fold and word not in artifacts:
        parent = next(iter(candidates))
        if parent in counts:
            counts[parent] -= count
    counts[word] = count
assert len(base) == len(set(base)) == 10000 and not set(base) & set(additions)
assert set(FOLD.values()) <= set(base) | set(additions), set(FOLD.values()) - set(base) - set(additions)
all_words = (set(base) | set(additions)) - DROP - set(FOLD)
assert all(w in counts and counts[w] >= 0 for w in all_words)
assert set(CAPTION_DIVISOR) <= all_words, set(CAPTION_DIVISOR) - all_words
for word, divisor in {**CAPTION_DIVISOR, **NAME_DIVISOR}.items():
    if word in counts:
        counts[word] = round(counts[word] / divisor)
# Oxford-based order (2026-12-17). Every word gets a CEFR level: the Oxford
# 3000/5000 level when it has one, otherwise the level whose band its
# frequency falls in. Frequency is the geometric mean of the subtitle rank and
# the general-English rank (general-frequency.tsv.gz), so neither film-only
# nor encyclopedic words dominate. Words go level by level (A1, A2, B1, B2,
# C1, then everything rarer), by frequency inside a level. The curated words
# above are always kept; the list is filled up to SIZE with the most frequent
# other dictionary words.
SIZE = 20000
LEVELS = ['a1', 'a2', 'b1', 'b2', 'c1']
LEVEL_END = [1000, 2000, 3000, 4500, 6500]      # frequency position limits for words outside Oxford
oxford = dict(line.split('\t') for line in (assets / 'oxford-levels.tsv').read_text().splitlines())
general = {}
for line in gzip.decompress((assets / 'general-frequency.tsv.gz').read_bytes()).decode().splitlines():
    word, count = line.split('\t')
    general[word] = int(count)
def uk_variants(word):
    """US spellings this word may be the British form of (colour → color)."""
    out = set()
    for a, b in (('our', 'or'), ('ise', 'ize'), ('isation', 'ization'), ('yse', 'yze'), ('tre', 'ter'),
                 ('ogue', 'og'), ('ence', 'ense'), ('lled', 'led'), ('lling', 'ling'), ('ller', 'ler')):
        if a in word:
            out.add(word.replace(a, b))
    return out - {word}
glossed = GLOSS_HEADWORDS
rejected = {line for line in (assets / 'frequency-rejected.txt').read_text().split('\n') if line and not line.startswith('#')}
all_words -= rejected          # the review also covers curated entries
pool = set(all_words)
for word, count in counts.items():
    if ((len(word) >= 3 or word in glossed) and count > 0 and word not in DROP and word not in artifacts and word not in FOLD and word not in rejected
            and parts.get(word, set()) - {'proper noun', 'abbreviation', 'symbol', 'suffix', 'prefix'}
            and not (aliases.get(word, set()) & (all_words | set(counts))) ):
        pool.add(word)
pool -= {w for w in pool - all_words if uk_variants(w) & pool}
by_subtitles = {w: i for i, w in enumerate(sorted(pool, key=lambda w: (-counts[w], w)), 1)}
by_general = {w: i for i, w in enumerate(sorted(pool, key=lambda w: (-general.get(w, 0), w)), 1)}
blend = {w: (by_subtitles[w] * by_general[w]) ** 0.5 for w in pool}
position = {w: i for i, w in enumerate(sorted(pool, key=lambda w: (blend[w], w)), 1)}
def level(word):
    # The easier of the Oxford level and the frequency level: very frequent
    # words (an, sir, kid) are not held back by a later Oxford label.
    by_frequency = next((i for i, end in enumerate(LEVEL_END) if position[word] <= end), len(LEVELS))
    return min(LEVELS.index(oxford[word]), by_frequency) if word in oxford else by_frequency
chosen = set(all_words) | {w for w in pool if w in oxford}
for word in sorted(pool - chosen, key=lambda w: position[w]):
    if len(chosen) >= SIZE:
        break
    chosen.add(word)
all_words = chosen
ordered = sorted(all_words, key=lambda word: (level(word), position[word], word))
assert len(ordered) == len(all_words) == SIZE, len(ordered)
(assets / 'english-frequency.txt').write_text('\n'.join(ordered)+'\n')
with (assets / 'frequency-levels.tsv').open('w') as out:
    for word in ordered:
        print(word, (LEVELS + ['c2'])[level(word)], sep='\t', file=out)
for form, base_word in FOLD.items():
    aliases[form] = {base_word}
with (assets / 'frequency-verb-aliases.tsv').open('w') as out:
    for form, bases in sorted(aliases.items()):
        if form in FOLD:
            print(form, FOLD[form], sep='\t', file=out)
            continue
        if (len(bases) == 1 and form not in invalid_forms and form not in verbs and form not in standalone and form not in all_words
            and (form in explicit_forms or form in fold_even_with_noun or 'noun' not in parts.get(form, set()))
            and next(iter(bases)) in all_words):
            print(form, next(iter(bases)), sep='\t', file=out)
print('headwords:', len(ordered), 'recognised forms:', sum(1 for _ in open(assets/'frequency-verb-aliases.tsv')))
