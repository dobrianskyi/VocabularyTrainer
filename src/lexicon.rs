use crate::library::normalize;
use anyhow::Result;
use std::{collections::HashMap, ops::Range};

pub struct Sense {
    pub meaning: String,
    pub pos: String,
    pub ipa: String,
}

pub struct Lexicon {
    parts: HashMap<String, Vec<String>>,
    /// Russian form → lemmas, asked from the dictionary database on demand
    /// (about 790,000 pairs stay on disk) and remembered for the run.
    russian: std::cell::RefCell<HashMap<String, Vec<String>>>,
    db: rusqlite::Connection,
    forms: HashMap<String, String>,
    senses: HashMap<String, Vec<Sense>>,
}
impl Lexicon {
    pub fn load() -> Result<Self> {
        let mut parts = HashMap::<String, Vec<String>>::new();
        let mut forms = HashMap::new();
        let mut senses = HashMap::new();
        for line in crate::dictionary::text("forms").lines() {
            if let Some((form, lemma)) = line.split_once('\t') {
                forms.insert(form.to_owned(), lemma.to_owned());
            }
        }
        for line in crate::dictionary::text("senses").lines() {
            let mut fields = line.split('\t');
            if let (Some(w), Some(pos), Some(m)) = (fields.next(), fields.next(), fields.next()) {
                let tags = parts.entry(w.to_owned()).or_default();
                if !tags.iter().any(|tag| tag == pos) {
                    tags.push(pos.to_owned());
                }
                let entries = senses.entry(w.to_owned()).or_insert_with(Vec::<Sense>::new);
                let meaning = normalize(m);
                entries.retain(|sense| sense.meaning != meaning);
                entries.push(Sense {
                    meaning,
                    pos: pos.into(),
                    ipa: fields.next().unwrap_or_default().into(),
                });
            }
        }
        // Authored additions are visible in every dictionary view, not only Discovery.
        for line in crate::dictionary::text("glosses").lines() {
            let f: Vec<_> = line.split('\t').collect();
            if f.len() < 3 {
                continue;
            }
            let tags = parts.entry(f[0].to_owned()).or_default();
            if !tags.iter().any(|p| p == f[1]) {
                tags.insert(0, f[1].to_owned());
            }
            let entries = senses.entry(f[0].to_owned()).or_default();
            let meaning = normalize(f[2]);
            entries.retain(|s| s.meaning != meaning);
            entries.insert(
                0,
                Sense {
                    meaning,
                    pos: f[1].into(),
                    ipa: String::new(),
                },
            );
        }
        for (form, base) in crate::verbs::irregular_aliases() {
            if !parts.contains_key(&form)
                && parts
                    .get(&base)
                    .is_some_and(|tags| tags.iter().any(|p| p == "verb"))
            {
                forms.entry(form).or_insert(base);
            }
        }
        Ok(Self {
            parts,
            russian: Default::default(),
            db: crate::dictionary::open()?,
            forms,
            senses,
        })
    }
    pub fn lookup(&self, input: &str) -> Vec<(String, String, String)> {
        let word = normalize(input);
        let collect = |word: &str| {
            let mut hits = self
                .entries(word)
                .iter()
                .map(|sense| (word.to_owned(), sense.meaning.clone(), sense.pos.clone()))
                .collect::<Vec<_>>();
            hits.sort_by(|a, b| (&a.2, &a.1).cmp(&(&b.2, &b.1)));
            hits
        };
        // A spelling may have its own entry as well as an inflected reading
        // (sleeping, saw), or two different bases (leaves).
        let mut hits = collect(&word);
        for part in [Some("verb"), Some("noun"), None] {
            if let Some(base) = self.pos_lemma(&word, part)
                && base != word
            {
                for hit in collect(base) {
                    if part.is_none_or(|p| hit.2 == p) && !hits.contains(&hit) {
                        hits.push(hit);
                    }
                }
            }
        }
        hits
    }

    pub(crate) fn pos_lemma(&self, word: &str, required: Option<&str>) -> Option<&str> {
        let exact = |key: &str, part: Option<&str>| {
            self.parts
                .get_key_value(key)
                .filter(|(_, tags)| part.is_none_or(|p| tags.iter().any(|t| t == p)))
                .map(|(lemma, _)| lemma.as_str())
        };
        // A noun such as "a saw" can also be an irregular past tense.
        if required == Some("noun")
            && (word.ends_with("ing") || exact(word, Some("verb")).is_some())
            && let Some(key) = exact(word, required)
        {
            return Some(key);
        }
        if let Some(base) = self.forms.get(word).and_then(|base| exact(base, required)) {
            return Some(base);
        }
        // The frequency list also includes regular forms missing from the
        // explicit dictionary aliases. Check the requested part before using it.
        if !word.contains(' ') {
            let base = crate::coverage::frequency_head(word);
            if base != word
                && let Some(key) = exact(base, required)
            {
                return Some(key);
            }
        }
        if let Some(key) = exact(word, required) {
            return Some(key);
        }
        if word.contains(' ') || !word.is_ascii() {
            return None;
        }
        // Only accept a stem present in the dictionary with a compatible part.
        for (suffix, ending) in [
            ("'s", ""),
            ("ies", "y"),
            ("ied", "y"),
            ("ying", "ie"),
            ("ing", ""),
            ("ing", "e"),
            ("ed", ""),
            ("ed", "e"),
            ("es", ""),
            ("s", ""),
        ] {
            let Some(stem) = word.strip_suffix(suffix) else {
                continue;
            };
            if stem.is_empty() || (suffix == "s" && (stem.len() < 2 || stem.ends_with('s'))) {
                continue;
            }
            if suffix == "es"
                && !["s", "x", "z", "ch", "sh", "o"]
                    .iter()
                    .any(|end| stem.ends_with(end))
            {
                continue;
            }
            let parts: &[&str] = match suffix {
                "'s" => &["noun"],
                "s" | "es" | "ies" => &["noun", "verb"],
                _ => &["verb"],
            };
            let candidate = format!("{stem}{ending}");
            for &part in parts {
                if required.is_none_or(|p| p == part)
                    && let Some(key) = exact(&candidate, Some(part))
                {
                    return Some(key);
                }
            }
            if matches!(suffix, "ed" | "ing")
                && stem.len() > 2
                && required.is_none_or(|p| p == "verb")
                && stem.as_bytes()[stem.len() - 1] == stem.as_bytes()[stem.len() - 2]
                && let Some(key) = exact(&stem[..stem.len() - 1], Some("verb"))
            {
                return Some(key);
            }
        }
        None
    }
    pub fn part_spans<'a>(&'a self, line: &str) -> Vec<(Range<usize>, &'a str)> {
        let chars: Vec<_> = line.chars().collect();
        let offsets: Vec<_> = line
            .char_indices()
            .map(|(i, _)| i)
            .chain([line.len()])
            .collect();
        let mut result = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if !chars[i].is_ascii_alphabetic() {
                i += 1;
                continue;
            }
            let start = i;
            let mut end = i;
            let mut single_end = start;
            let mut best = None;
            let mut first_lemma = None;
            for length in 1..=10 {
                while end < chars.len()
                    && (chars[end].is_ascii_alphabetic()
                        || matches!(chars[end], '\'' | '’' | '-')
                            && chars.get(end + 1).is_some_and(char::is_ascii_alphabetic))
                {
                    end += 1;
                }
                let word = chars[start..end]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase()
                    .replace('’', "'");
                let mut found = self.pos_lemma(&word, None);
                if length == 1 {
                    single_end = end;
                    first_lemma = found;
                } else if found.is_none()
                    && let Some((_, tail)) = word.split_once(' ')
                    && let Some(first) = first_lemma
                {
                    // Only verbal phrases accept an inflected first word. A fixed
                    // farewell like “see you” does not cover “saw you”.
                    found = self.pos_lemma(&format!("{first} {tail}"), Some("verb"));
                }
                if let Some(lemma) = found {
                    best = Some((end, lemma));
                }
                if chars.get(end) != Some(&' ')
                    || !chars.get(end + 1).is_some_and(char::is_ascii_alphabetic)
                {
                    break;
                }
                end += 1;
            }
            i = best.map_or(single_end, |(end, _)| end);
            let lemma = best.map(|(_, lemma)| lemma);
            let prefix: String = chars[..start]
                .iter()
                .rev()
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| c.is_ascii_alphabetic())
                .copied()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let form = chars[start..single_end]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            if single_end == i {
                let spoken = &line[offsets[start]..offsets[i]];
                if let Some(split) = spoken.find(['’', '\'']) {
                    let subject = spoken[..split].to_ascii_lowercase();
                    let suffix = spoken[split..]
                        .trim_start_matches(['’', '\''])
                        .to_ascii_lowercase();
                    if matches!(
                        subject.as_str(),
                        "i" | "we" | "you" | "they" | "he" | "she" | "it"
                    ) && matches!(suffix.as_str(), "ve" | "m" | "re" | "s" | "ll" | "d")
                    {
                        let boundary = offsets[start] + split;
                        result.push((offsets[start]..boundary, "pronoun"));
                        result.push((boundary..offsets[i], "verb"));
                        continue;
                    }
                }
                if form == "when" && !prefix.is_empty() {
                    let next = line[offsets[i]..]
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(
                        next.as_str(),
                        "i" | "you" | "he" | "she" | "we" | "they" | "it"
                    ) {
                        result.push((offsets[start]..offsets[i], "conjunction"));
                        continue;
                    }
                }
                if matches!(form.as_str(), "a" | "an" | "the") {
                    result.push((offsets[start]..offsets[i], "article"));
                    continue;
                }
                if matches!(
                    form.as_str(),
                    "i" | "we" | "you" | "they" | "he" | "she" | "it"
                ) {
                    result.push((offsets[start]..offsets[i], "pronoun"));
                    continue;
                }
            }
            let prefix = prefix.to_ascii_lowercase();
            let preferred = match prefix.as_str() {
                "i" | "you" | "we" | "they" | "he" | "she" | "it" | "to" | "will" | "can"
                | "should" | "could" | "would" | "has" | "have" | "had" | "ve" => "verb",
                "a" | "an" | "the" | "my" | "your" | "his" | "her" | "our" | "their" | "these"
                | "those" | "many" | "two" | "three" => "noun",
                "very" | "quite" => "adjective",
                _ if form.ends_with("ing") || form.ends_with("ed") => "verb",
                _ if !prefix.is_empty()
                    && result.last().is_some_and(|(_, p)| *p == "noun")
                    && (form.ends_with('s') || prefix.ends_with('s')) =>
                {
                    "verb"
                }
                _ if form.ends_with('s') => "noun",
                _ if self.forms.contains_key(&form) => "verb",
                _ => "",
            };
            let lemma = if single_end == i && !preferred.is_empty() {
                self.pos_lemma(&form, Some(preferred)).or(lemma)
            } else {
                lemma
            };
            if let Some(key) = lemma
                && let Some(tags) = self.parts.get(key)
            {
                let pos = if key.contains(' ') {
                    "expression"
                } else {
                    tags.iter()
                        .find(|t| t.as_str() == preferred)
                        .unwrap_or(&tags[0])
                        .as_str()
                };
                result.push((offsets[start]..offsets[i], pos));
            }
        }
        result
    }
    pub fn entries(&self, word: &str) -> &[Sense] {
        self.senses.get(word).map(Vec::as_slice).unwrap_or_default()
    }
    pub fn sense(&self, word: &str, meaning: &str) -> Option<&Sense> {
        let meaning = normalize(meaning);
        self.entries(&normalize(word))
            .iter()
            .find(|s| s.meaning == meaning)
    }
    // Only disambiguate individual words that have multiple parts of speech.
    pub fn matches_example_part(&self, line: &str, word: &str, meaning: &str) -> bool {
        let senses = self.entries(word);
        let Some(sense) = senses.iter().find(|s| s.meaning == meaning) else {
            return true;
        };
        if word.contains(' ') || !senses.iter().any(|s| s.pos != sense.pos) {
            return true;
        }
        let Some(target) = self.span(line, word, false) else {
            return false;
        };
        self.part_spans(line)
            .iter()
            .find(|(span, _)| *span == target)
            .is_none_or(|(_, pos)| *pos == sense.pos)
    }
    /// Every dictionary form of a Russian word form («моя» → мой, мыть).
    /// Forms are lower-case and ё-folded (build-ru-lemmas.py).
    pub(crate) fn ru_lemmas(&self, form: &str) -> Vec<String> {
        if let Some(found) = self.russian.borrow().get(form) {
            return found.clone();
        }
        let found: Vec<String> = self
            .db
            .prepare_cached("SELECT lemma FROM ru_lemmas WHERE form=?")
            .and_then(|mut s| s.query_map([form], |r| r.get(0)).map(|rows| rows.flatten().collect()))
            .unwrap_or_default();
        self.russian.borrow_mut().insert(form.to_owned(), found.clone());
        found
    }
    fn matches(&self, token: &str, goal: &str, ru: bool) -> bool {
        if token == goal {
            return true;
        }
        if ru {
            let mut goals = self.ru_lemmas(goal);
            goals.push(goal.to_owned());
            if self.ru_lemmas(token).iter().map(String::as_str).chain([token]).any(|lemma| goals.iter().any(|g| g == lemma)) {
                return true;
            }
            // Short adjectives («совместимы», «готов») of words outside the
            // table: compare them with the stem of the full form.
            // Short forms drop one н of -нн- (уверенный → уверен).
            return ["ый", "ий", "ой"].iter().filter_map(|end| goal.strip_suffix(end))
                .flat_map(|stem| [Some(stem), stem.strip_suffix('н').filter(|s| s.ends_with('н'))])
                .flatten()
                .any(|stem| {
                    stem.chars().count() > 2
                        && token.strip_prefix(stem).is_some_and(|rest| matches!(rest, "" | "а" | "о" | "ы" | "и"))
                });
        }
        if self.forms.get(token).is_some_and(|base| base == goal)
            || crate::coverage::frequency_head(token) == goal
        {
            return true;
        }
        if let Some(tags) = self.parts.get(goal) {
            return tags
                .iter()
                .any(|part| self.pos_lemma(token, Some(part)) == Some(goal));
        }
        // User-defined words may not have a dictionary entry.
        if token.is_ascii() && goal.is_ascii() && !goal.is_empty() {
            let forms = crate::verbs::regular(goal);
            return token == forms.third || token == forms.past || token == forms.ing;
        }
        false
    }
    pub fn span(&self, sentence: &str, meaning: &str, ru: bool) -> Option<Range<usize>> {
        let word_char = |c: char| c.is_alphabetic() || matches!(c, '\'' | '’' | '\u{301}' | '-');
        let mut start = None;
        let mut tokens = vec![];
        for (i, c) in sentence
            .char_indices()
            .chain(std::iter::once((sentence.len(), ' ')))
        {
            if word_char(c) {
                start.get_or_insert(i);
            } else if let Some(a) = start.take() {
                tokens.push((a..i, normalize(&sentence[a..i])));
            }
        }
        let mut hits = Vec::new();
        for gloss in meaning.split([',', ';']) {
            let gloss = normalize(gloss);
            let parts: Vec<_> = gloss.split_whitespace().collect();
            if parts.is_empty() {
                continue;
            }
            for chunk in tokens.windows(parts.len()) {
                if chunk.windows(2).all(|p| {
                    sentence[p[0].0.end..p[1].0.start]
                        .chars()
                        .all(char::is_whitespace)
                }) && chunk
                    .iter()
                    .zip(&parts)
                    .all(|((_, w), g)| self.matches(w, g, ru))
                {
                    hits.push(chunk[0].0.start..chunk.last()?.0.end);
                }
            }
        }
        let first = hits.first()?;
        hits.iter().all(|r| r == first).then(|| first.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phrasal_verbs_are_found_with_the_verb_in_any_form() {
        let lex = Lexicon::load().unwrap();
        for (sentence, phrase) in [
            ("He gave up smoking last year.", "give up"),
            ("She is looking forward to the trip.", "look forward to"),
            ("Turn off the light, please.", "turn off"),
            ("We found out the truth.", "find out"),
        ] {
            let span = lex.span(sentence, phrase, false);
            assert!(span.is_some(), "{phrase} in {sentence}");
        }
    }
    #[test]
    fn russian_meanings_are_found_in_any_form() -> Result<()> {
        let lex = Lexicon::load()?;
        for (sentence, meaning, word) in [
            ("Мы были дома.", "быть", "были"),
            ("Ты знаешь его?", "знать", "знаешь"),
            ("У меня нет времени.", "время", "времени"),
            ("Это моя сумка.", "мой", "моя"),
            ("Мне нужна помощь.", "нужный", "нужна"),
            ("Эти программы совместимы.", "совместимый", "совместимы"),
            ("Они были неосведомлены об опасности.", "неосведомлённый", "неосведомлены"),
            ("Это платье из льна.", "лён", "льна"),
            ("Положи это туда.", "там, туда", "туда"),
        ] {
            let span = lex.span(sentence, meaning, true).unwrap_or_else(|| panic!("{meaning}: {sentence}"));
            assert_eq!(&sentence[span], word);
        }
        Ok(())
    }
    #[test]
    fn rivplayer_parts_keep_utf8_offsets_and_context() -> Result<()> {
        let lex = Lexicon::load()?;
        let line = "«We took off. They run. A run!»";
        let tags: Vec<_> = lex
            .part_spans(line)
            .into_iter()
            .map(|(range, pos)| (&line[range], pos))
            .collect();
        assert!(tags.contains(&("took off", "expression")));
        assert!(tags.contains(&("run", "verb")));
        assert!(tags.contains(&("run", "noun")));
        let clause = "I was reading when I saw you.";
        let tags: Vec<_> = lex
            .part_spans(clause)
            .into_iter()
            .map(|(r, pos)| (&clause[r], pos))
            .collect();
        assert!(tags.contains(&("saw", "verb")));
        assert!(tags.contains(&("you", "pronoun")));
        assert!(tags.contains(&("when", "conjunction")));
        let question = "Have you printed the map yet?";
        assert!(
            lex.part_spans(question)
                .iter()
                .any(|(r, p)| &question[r.clone()] == "printed" && *p == "verb")
        );
        Ok(())
    }
}
