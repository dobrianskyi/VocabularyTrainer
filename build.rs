use std::{env, path::{Path, PathBuf}, process::Command};
fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let project = if manifest.join("scripts/build-example-db.py").is_file() {
        manifest
    } else {
        manifest.parent().unwrap().join("VocabularyTrainer")
    };
    let builder = project.join("scripts/build-example-db.py");
    let fixture = project.join("tests/fixtures/authored-examples.tsv");
    for path in [builder.clone(), project.join("assets/authored-frequency-examples.tsv"), fixture.clone(),
        project.join("assets/lesson-examples.tsv"), project.join("assets/frequency-glosses.tsv")] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    build(&builder, &out.join("authored-examples.sqlite3"), None);
    // Unit tests use a small fixed dictionary: the real one is rewritten in batches.
    build(&builder, &out.join("test-examples.sqlite3"), fixture.is_file().then_some(&fixture));
}
fn build(builder: &Path, output: &Path, authored: Option<&PathBuf>) {
    let mut command = Command::new("python3");
    command.arg(builder).arg(output);
    if let Some(path) = authored {
        command.arg(path);
    }
    let status = command.status().expect("python3 is required to build the examples database");
    assert!(status.success(), "failed to build the examples database");
}
