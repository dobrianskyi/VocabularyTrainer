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
""".split())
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
learning>learn dating>date reading>read killing>kill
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
ordered = sorted(all_words, key=lambda word: (-counts[word], word))
assert len(ordered) == len(all_words)
(assets / 'english-frequency.txt').write_text('\n'.join(ordered)+'\n')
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
