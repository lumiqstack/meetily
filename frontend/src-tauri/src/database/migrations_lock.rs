//! A migration that has shipped has already run against users' databases, so
//! its file must never change: sqlx refuses to open a database whose applied
//! migrations no longer match. `migrations.lock` records each file's SHA-256
//! (line endings normalised to LF) and this test fails on any difference.

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[test]
fn shipped_migrations_are_unchanged_and_new_ones_are_recorded() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let locked: BTreeMap<String, String> = std::fs::read_to_string(root.join("migrations.lock"))
        .unwrap()
        .lines()
        .map(|line| {
            let (hash, name) = line.split_once("  ").expect("line is `<sha256>  <file>`");
            (name.to_string(), hash.to_string())
        })
        .collect();

    let mut actual = BTreeMap::new();
    for entry in std::fs::read_dir(root.join("migrations")).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        actual.insert(name, format!("{:x}", Sha256::digest(text.as_bytes())));
    }

    let mut problems = Vec::new();
    for (name, hash) in &locked {
        match actual.get(name) {
            None => problems.push(format!("{name}: shipped migration was deleted or renamed")),
            Some(now) if now != hash => problems.push(format!(
                "{name}: shipped migration was edited; revert it and add a new migration instead"
            )),
            Some(_) => {}
        }
    }
    for (name, hash) in &actual {
        if !locked.contains_key(name) {
            problems.push(format!("{name}: new migration; add this line to migrations.lock: {hash}  {name}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
