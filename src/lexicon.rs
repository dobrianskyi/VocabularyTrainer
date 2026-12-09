use crate::library::normalize;
use anyhow::Result;
use std::{collections::HashMap, io::Read, ops::Range};

pub fn unpack(bytes: &[u8]) -> Result<String> {
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes).read_to_string(&mut text)?;
    Ok(text)
}

pub struct Sense {
    pub meaning: String,
    pub pos: String,
    pub example: String,
    pub ipa: String,
}

pub struct Lexicon {
    parts: HashMap<String, Vec<String>>,
    /// Sorted (form, lemma) pairs; a form may have several lemmas.
    russian: Vec<(&'static str, &'static str)>,
    forms: HashMap<String, String>,
    senses: HashMap<String, Vec<Sense>>,
}
impl Lexicon {
    pub fn load() -> Result<Self> {
        let mut parts = HashMap::<String, Vec<String>>::new();
        let mut forms = HashMap::new();
        let mut senses = HashMap::new();
        for line in unpack(include_bytes!("../assets/senses.tsv.gz"))?.lines() {
            let mut fields = line.split('\t');
            if let (Some(w), Some(pos), Some(m)) = (fields.next(), fields.next(), fields.next()) {
                if pos == "=" {
                    forms.insert(w.into(), m.into());
                } else {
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
                        example: fields.next().unwrap_or_default().into(),
                        ipa: fields.next().unwrap_or_default().into(),
                    });
                }
            }
        }
        // Authored additions are visible in every dictionary view, not only Discovery.
        for line in include_str!("../assets/frequency-glosses.tsv").lines() {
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
                    example: f.get(3).unwrap_or(&"").to_string(),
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
        // Already lower-case, ё-folded and sorted by build-ru-lemmas.py; kept
        // for the whole run, so the text is leaked instead of copied per entry.
        let text: &'static str = Box::leak(unpack(include_bytes!("../assets/ru-lemmas.tsv.gz"))?.into_boxed_str());
        let russian: Vec<_> = text.lines().filter_map(|s| s.split_once('\t')).collect();
        debug_assert!(russian.windows(2).all(|w| w[0] <= w[1]));
        Ok(Self {
            parts,
            russian,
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
        let hits = collect(&word);
        if hits.is_empty()
            && let Some(lemma) = self.forms.get(&word)
        {
            return collect(lemma);
        }
        hits
    }
    pub(crate) fn pos_lemma(&self, word: &str, required: Option<&str>) -> Option<&str> {
        let exact = |key: &str| {
            self.parts
                .get_key_value(key)
                .filter(|(_, tags)| required.is_none_or(|p| tags.iter().any(|t| t == p)))
                .map(|(lemma, _)| lemma.as_str())
        };
        if let Some(lemma) = self
            .forms
            .get(word)
            .and_then(|lemma| exact(lemma))
            .or_else(|| exact(word))
        {
            return Some(lemma);
        }
        for (suffix, ending) in [
            ("'s", ""),
            ("ies", "y"),
            ("ied", "y"),
            ("ing", ""),
            ("ing", "e"),
            ("ed", ""),
            ("ed", "e"),
            ("es", ""),
            ("s", ""),
        ] {
            if let Some(base) = word.strip_suffix(suffix) {
                if let Some(lemma) = exact(&format!("{base}{ending}")) {
                    return Some(lemma);
                }
                if matches!(suffix, "ed" | "ing")
                    && base.len() >= 2
                    && base.as_bytes()[base.len() - 1] == base.as_bytes()[base.len() - 2]
                    && let Some(lemma) = exact(&base[..base.len() - 1])
                {
                    return Some(lemma);
                }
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
            let preferred = match prefix.to_ascii_lowercase().as_str() {
                "i" | "you" | "we" | "they" | "he" | "she" | "to" | "will" | "can" | "should"
                | "could" | "would" => "verb",
                "a" | "an" | "the" | "my" | "your" => "noun",
                "very" | "quite" => "adjective",
                _ if self.forms.contains_key(form.as_str())
                    || form.ends_with("ing")
                    || form.ends_with("ed") =>
                {
                    "verb"
                }
                _ => "",
            };
            // Some participles also have their own adjective entry (e.g. "printed").
            // After a subject or perfect auxiliary, try the verb inflection first.
            let verb_context = matches!(
                prefix.to_ascii_lowercase().as_str(),
                "i" | "you"
                    | "we"
                    | "they"
                    | "he"
                    | "she"
                    | "have"
                    | "has"
                    | "had"
                    | "already"
                    | "just"
                    | "ve"
            ) || (form.ends_with("ing")
                && matches!(
                    prefix.to_ascii_lowercase().as_str(),
                    "am" | "is" | "are" | "was" | "were" | "m" | "re"
                ));
            let verbal =
                single_end == i && verb_context && (form.ends_with("ed") || form.ends_with("ing"));
            let lemma = if verbal {
                self.pos_lemma(&form, Some("verb")).or(lemma)
            } else {
                lemma
            };
            if let Some(key) = lemma
                && let Some(tags) = self.parts.get(key)
            {
                let pos = if verbal && tags.iter().any(|p| p == "verb") {
                    "verb"
                } else if key.contains(' ') {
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
    fn ru_lemmas<'a>(&'a self, form: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        let start = self.russian.partition_point(|(f, _)| *f < form);
        self.russian[start..].iter().take_while(move |(f, _)| *f == form).map(|(_, lemma)| *lemma)
    }
    fn matches(&self, token: &str, goal: &str, ru: bool) -> bool {
        if token == goal {
            return true;
        }
        if ru {
            let goals: Vec<&str> = self.ru_lemmas(goal).chain([goal]).collect();
            if self.ru_lemmas(token).chain([token]).any(|lemma| goals.contains(&lemma)) {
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
        if let Some(lemma) = self.forms.get(token) {
            return lemma == goal;
        }
        for (end, replace) in [
            ("ies", "y"),
            ("ied", "y"),
            ("es", ""),
            ("s", ""),
            ("ed", ""),
            ("ed", "e"),
            ("ing", ""),
            ("ing", "e"),
        ] {
            if let Some(base) = token.strip_suffix(end) {
                if format!("{base}{replace}") == goal {
                    return true;
                }
                if matches!(end, "ed" | "ing")
                    && goal.is_ascii()
                    && goal
                        .chars()
                        .last()
                        .is_some_and(|c| base.strip_suffix(c) == Some(goal))
                {
                    return true;
                }
            }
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
