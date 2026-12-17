use std::{env, path::{Path, PathBuf}, process::Command};
fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let project = if manifest.join("scripts/build-dictionary-db.py").is_file() {
        manifest
    } else {
        manifest.parent().unwrap().join("VocabularyTrainer")
    };
    let builder = project.join("scripts/build-dictionary-db.py");
    let fixture = project.join("tests/fixtures/authored-examples.tsv");
    println!("cargo:rerun-if-changed={}", builder.display());
    println!("cargo:rerun-if-changed={}", fixture.display());
    for source in ["authored-frequency-examples.tsv", "lesson-examples.tsv", "frequency-glosses.tsv",
        "senses.tsv.gz", "pronunciation.tsv.gz", "english-frequency.txt", "frequency-levels.tsv", "tense-examples.tsv", "phrasal-verbs.tsv", "phrasal-examples.tsv", "frequency-verb-aliases.tsv",
        "verb-forms.tsv", "ru-lemmas.tsv.gz"] {
        println!("cargo:rerun-if-changed={}", project.join("assets").join(source).display());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    build(&builder, &out.join("dictionary.sqlite3.gz"), None);
    // Unit tests use a small fixed set of authored examples: the real one is rewritten in batches.
    build(&builder, &out.join("test-dictionary.sqlite3.gz"), fixture.is_file().then_some(&fixture));
}
fn build(builder: &Path, output: &Path, authored: Option<&PathBuf>) {
    let mut command = Command::new("python3");
    command.arg(builder).arg(output);
    if let Some(path) = authored {
        command.arg(path);
    }
    let status = command.status().expect("python3 is required to build the dictionary database");
    assert!(status.success(), "failed to build the dictionary database");
}
