//! Explicit irregular paradigms plus regular English spelling rules.
use crate::{lexicon::Lexicon, library::normalize};
use eframe::egui::{self, Ui};
use std::sync::OnceLock;
#[derive(Clone)]
pub(crate) struct Forms {
    pub base: String,
    pub past: String,
    pub participle: String,
    pub third: String,
    pub ing: String,
    pub note: String,
}
fn rows() -> &'static Vec<Forms> {
    static ROWS: OnceLock<Vec<Forms>> = OnceLock::new();
    ROWS.get_or_init(|| {
        include_str!("../assets/verb-forms.tsv")
            .lines()
            .filter_map(|line| {
                let f: Vec<_> = line.split('\t').collect();
                (f.len() >= 5).then(|| Forms {
                    base: f[0].trim().into(),
                    past: f[1].into(),
                    participle: f[2].into(),
                    third: f[3].into(),
                    ing: f[4].into(),
                    note: f.get(5).unwrap_or(&"").to_string(),
                })
            })
            .collect()
    })
}
pub(crate) fn irregular_aliases() -> Vec<(String, String)> {
    let mut result = Vec::new();
    for row in rows() {
        for field in [&row.past, &row.participle, &row.third, &row.ing] {
            for form in field.split(" / ") {
                if form != "—" && form != row.base && !form.contains(' ') {
                    result.push((form.to_owned(), row.base.clone()));
                }
            }
        }
    }
    result
}
fn verb(lex: &Lexicon, word: &str) -> bool {
    lex.entries(word).iter().any(|s| s.pos == "verb")
}
fn lemma(lex: &Lexicon, word: &str) -> String {
    let alias = match word {
        "realised" => Some("realise"),
        "lookin" => Some("look"),
        "goin" => Some("go"),
        "comin" => Some("come"),
        "doin" => Some("do"),
        "gettin" => Some("get"),
        "talkin" => Some("talk"),
        _ => None,
    };
    if let Some(base) = alias {
        return base.into();
    }
    if rows().iter().any(|r| r.base == word) {
        return word.into();
    }
    if let Some(base) = lex.pos_lemma(word, Some("verb"))
        && base != word {
            return base.into();
        }
    for (suffix, ending) in [
        ("ies", "y"),
        ("ied", "y"),
        ("ing", ""),
        ("ing", "e"),
        ("ed", ""),
        ("ed", "e"),
        ("es", ""),
        ("s", ""),
    ] {
        if let Some(stem) = word.strip_suffix(suffix) {
            let candidate = format!("{stem}{ending}");
            if verb(lex, &candidate) {
                return candidate;
            }
            if matches!(suffix, "ing" | "ed") && stem.len() > 2 {
                let bytes = stem.as_bytes();
                if bytes[bytes.len() - 1] == bytes[bytes.len() - 2]
                    && verb(lex, &stem[..stem.len() - 1])
                {
                    return stem[..stem.len() - 1].into();
                }
            }
        }
    }
    word.into()
}
fn regular(base: &str) -> Forms {
    let vowel = |c: u8| b"aeiou".contains(&c);
    let b = base.as_bytes();
    let n = b.len();
    let consonant_y = n > 1 && b[n - 1] == b'y' && !vowel(b[n - 2]);
    let vowels = b
        .iter()
        .enumerate()
        .filter(|(i, c)| vowel(**c) && (*i == 0 || !vowel(b[i - 1])))
        .count();
    let explicit = matches!(
        base,
        "admit"
            | "commit"
            | "permit"
            | "refer"
            | "prefer"
            | "occur"
            | "regret"
            | "control"
            | "equip"
            | "kidnap"
            | "format"
            | "handicap"
            | "program"
            | "outfit"
            | "submit"
            | "transmit"
            | "omit"
            | "defer"
            | "infer"
            | "confer"
            | "transfer"
            | "abet"
            | "acquit"
            | "allot"
            | "befit"
            | "compel"
            | "concur"
            | "corral"
            | "demur"
            | "deter"
            | "dispel"
            | "embed"
            | "emit"
            | "entrap"
            | "excel"
            | "expel"
            | "fulfil"
            | "incur"
            | "instil"
            | "patrol"
            | "propel"
            | "rebel"
            | "rebut"
            | "repel"
            | "recur"
            | "upset"
    );
    let doubled = n > 2
        && !vowel(b[n - 1])
        && !b"wxy".contains(&b[n - 1])
        && vowel(b[n - 2])
        && !vowel(b[n - 3])
        && (vowels == 1 || explicit);
    let past = if base.ends_with('e') {
        format!("{base}d")
    } else if consonant_y {
        format!("{}ied", &base[..n - 1])
    } else if base.ends_with('c') {
        format!("{base}ked")
    } else if doubled {
        format!("{base}{}ed", b[n - 1] as char)
    } else {
        format!("{base}ed")
    };
    let ing = if base.ends_with("ie") {
        format!("{}ying", &base[..n - 2])
    } else if base.ends_with('e')
        && !base.ends_with("ee")
        && !base.ends_with("ye")
        && !base.ends_with("oe")
    {
        format!("{}ing", &base[..n - 1])
    } else if base.ends_with('c') {
        format!("{base}king")
    } else if doubled {
        format!("{base}{}ing", b[n - 1] as char)
    } else {
        format!("{base}ing")
    };
    let third = if consonant_y {
        format!("{}ies", &base[..n - 1])
    } else if ["s", "x", "z", "ch", "sh", "o"]
        .iter()
        .any(|s| base.ends_with(s))
    {
        format!("{base}es")
    } else {
        format!("{base}s")
    };
    Forms {
        base: base.into(),
        participle: past.clone(),
        past,
        third,
        ing,
        note: "Regular verb (правильный глагол).".into(),
    }
}
pub(crate) fn forms(lex: &Lexicon, word: &str, meaning: &str) -> Vec<Forms> {
    let normalized = normalize(word);
    let word = normalized
        .strip_prefix("to ")
        .unwrap_or(&normalized)
        .to_owned();
    let meaning = normalize(meaning);
    let (head, tail) = word.split_once(' ').unwrap_or((&word, ""));
    let base = if head == "saw" && (meaning.contains("вид") || meaning.contains("смотр")) {
        "see".into()
    } else if head == "found" && (meaning.contains("най") || meaning.contains("наход")) {
        "find".into()
    } else if head == "found" {
        "found".into()
    } else if head == "lay" && meaning.contains("леж") {
        "lie".into()
    } else {
        lemma(lex, head)
    };
    let lexical_modal = (base == "can"
        && meaning.contains("консерв")
        && !meaning.contains("мочь")
        && !meaning.contains("уметь"))
        || (base == "will" && (meaning.contains("завещ") || meaning.contains("волев")));
    let mut found: Vec<_> = if lexical_modal {
        vec![]
    } else {
        rows().iter().filter(|r| r.base == base).cloned().collect()
    };
    if base == "lie" && found.len() > 1 {
        if tail.starts_with("down") {
            found.retain(|r| r.past == "lay");
        } else if meaning.contains("лга") || meaning.contains("вра") || meaning.contains("лж")
        {
            found.retain(|r| r.past == "lied");
        } else if meaning.contains("леж") || meaning.contains("лечь") {
            found.retain(|r| r.past == "lay");
        }
    }
    if found.is_empty() {
        found.push(regular(&base));
    }
    if !tail.is_empty() {
        for r in &mut found {
            for field in [
                &mut r.base,
                &mut r.past,
                &mut r.participle,
                &mut r.third,
                &mut r.ing,
            ] {
                if field != "—" {
                    *field = field
                        .split(" / ")
                        .map(|f| format!("{f} {tail}"))
                        .collect::<Vec<_>>()
                        .join(" / ");
                }
            }
        }
    }
    found
}
pub(crate) fn show(ui: &mut Ui, lex: &Lexicon, word: &str, meaning: &str) {
    for f in forms(lex, word, meaning) {
        ui.add_space(4.);
        ui.label(egui::RichText::new("Verb forms · Формы глагола").strong());
        crate::design::stats_table(
            ui,
            &format!("verb-forms-{}-{}", word, f.past),
            &[
                ("Base · V1", f.base),
                ("Past Simple · V2", f.past),
                ("Past Participle · V3", f.participle),
                ("He / she / it", f.third),
                ("-ing", f.ing),
            ],
        );
        if !f.note.is_empty() {
            ui.weak(f.note);
        }
    }
}
